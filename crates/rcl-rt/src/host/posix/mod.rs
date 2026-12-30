//! A machine behind a shell (design/runtime.md, section 4.3).
//!
//! `ssh` and `sudo` reach a machine through a [`Transport`]: something that
//! starts a command there, writes its input, reads its two outputs and ends
//! it. Everything else is here, once for both.
//!
//! Each call of the machine interface is one start of `sh`. Its command line
//! is the fixed text [`COMMAND`]. The mark of the call, the script and the
//! input of the call follow on standard input, so no value is ever part of a
//! command line (sessions.md, section 5.1). The bootstrap reads the script
//! with the `read` of the shell, which takes single bytes, so the rest of the
//! input stays for the program of `exec` or for the content of `write`.
//!
//! Before it reads anything, the bootstrap tests with `kill -0 -$$` whether
//! its shell leads a process group. If it does not and the machine has
//! `setsid`, it replaces itself by `setsid sh` with the same text. The shell
//! keeps its process id, so the transport still reports the exit code or the
//! signal of the program, which replaces the shell with `exec`. Then it skips
//! lines up to the mark, which is random for each call, and reports its
//! process id and whether it leads a group. Text that a login or `sudo`
//! prints before that report is ignored.
//!
//! The scripts are text resources of this module. They find a program in
//! `PATH` themselves, tell the two forms of `stat` apart, and report a
//! failure as one line with the mark, a code and a text. The runtime never
//! parses a message of the system; it only shows it.
//!
//! When the deadline of a call passes or the run is canceled, the machine
//! starts one more `sh` through the transport, which sends `TERM` and,
//! five seconds later, `KILL`: to the group if the shell of the call leads
//! one, and otherwise to the process alone. The call fails as soon as that
//! script has started. If the shell of the call has not reported its process
//! id yet, the machine first waits for that, ten seconds at most: without the
//! id, the process would go on.

mod call;
mod keep;
mod stream;

use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use call::{Call, Done, Kind, Reader};
pub(super) use call::{find, mark, not_started};
use stream::Received;

use super::feed::Feed;
use super::{
    CERTIFICATE_STORES, Connection, CreateRequest, Created, DirectoryRequest, ExecRequest,
    ExecResult, Exit, Failure, Fate, FileInfo, FileKind, Keep, Kept, Machine, NetSettings, Network,
    PROXY_VARIABLES, Progress, Removal, Route, STORE_MAX, Source, Stream, WriteRequest, Written,
    unsupported,
};
use crate::clock::Watch;
use crate::diag::Code;
use crate::message::{Message, public, subject};
use crate::say;

/// The bootstrap: the script that every call starts with. It holds no line
/// feed, no `!`, no single quote and no `\\` followed by `\\` or a quote, so
/// that a login shell of another family passes it on unchanged.
pub const BOOTSTRAP: &str = concat!(
    "if kill -0 -$$ 2>/dev/null; then rcl_g=1; ",
    "elif [ \"$0\" = rcl ] && command -v setsid >/dev/null 2>&1; ",
    "then exec setsid sh -c \"$1\" rcls \"$1\"; ",
    "else rcl_g=0; fi; ",
    "while :; do IFS= read -r rcl_m || exit 125; ",
    "case $rcl_m in rclmark-*) break;; esac; done; ",
    "printf \"%s %s %s\\n\" \"$rcl_m\" $$ $rcl_g; ",
    "printf \"%s\\n\" \"$rcl_m\" >&2; ",
    "IFS= read -r rcl_n || exit 125; ",
    "rcl_e=$(printf \"\\n.\"); rcl_e=${rcl_e%.}; rcl_s=; ",
    "while [ \"$rcl_n\" -gt 0 ] && IFS= read -r rcl_l; ",
    "do rcl_s=$rcl_s$rcl_l$rcl_e; rcl_n=$((rcl_n-1)); done; ",
    "eval \"$rcl_s\"",
);

/// The command line of every call: `sh` runs the bootstrap, which is its
/// own first argument so that it can start itself again under `setsid`.
pub const COMMAND: [&str; 5] = ["sh", "-c", "eval \"$1\"", "rcl", BOOTSTRAP];

/// The scripts, by name, for tests that read them.
pub const SCRIPTS: [(&str, &str); 22] = [
    ("prelude.sh", PRELUDE),
    ("system.sh", SYSTEM),
    ("keep.sh", KEEP),
    ("attach.sh", ATTACH),
    ("stat.sh", STAT),
    ("list.sh", LIST),
    ("read.sh", READ),
    ("look.sh", LOOK),
    ("attrs.sh", ATTRS),
    ("write.sh", WRITE),
    ("receive.sh", RECEIVE),
    ("same.sh", SAME),
    ("mkdir.sh", MKDIR),
    ("remove.sh", REMOVE),
    ("link.sh", LINK),
    ("create.sh", CREATE),
    ("exec.sh", EXEC),
    ("kill.sh", KILL),
    ("kernel.sh", KERNEL),
    ("bootid.sh", BOOT_ID),
    ("reboot.sh", REBOOT),
    ("net.sh", NET),
];

const PRELUDE: &str = include_str!("prelude.sh");
const SYSTEM: &str = include_str!("system.sh");
const KEEP: &str = include_str!("keep.sh");
const ATTACH: &str = include_str!("attach.sh");
const STAT: &str = include_str!("stat.sh");
const LIST: &str = include_str!("list.sh");
const READ: &str = include_str!("read.sh");
const LOOK: &str = include_str!("look.sh");
const ATTRS: &str = include_str!("attrs.sh");
const WRITE: &str = include_str!("write.sh");
const RECEIVE: &str = include_str!("receive.sh");
const SAME: &str = include_str!("same.sh");
const MKDIR: &str = include_str!("mkdir.sh");
const REMOVE: &str = include_str!("remove.sh");
const LINK: &str = include_str!("link.sh");
const CREATE: &str = include_str!("create.sh");
const EXEC: &str = include_str!("exec.sh");
const KILL: &str = include_str!("kill.sh");
const KERNEL: &str = include_str!("kernel.sh");
const BOOT_ID: &str = include_str!("bootid.sh");
const REBOOT: &str = include_str!("reboot.sh");
const NET: &str = include_str!("net.sh");

/// The input of a command: the transport copies it to the standard input
/// and then closes that.
pub type Input = Box<dyn Read + Send>;

/// What a [`Channel`] reports.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Event {
    /// A piece of an output, in its order.
    Output(Stream, Vec<u8>),
    /// The command ended. Both outputs reached their ends before.
    Exit(Exit),
    /// The channel ended without an exit status: the connection was lost.
    Lost(Message),
}

/// A command that runs on a machine.
///
/// Dropping a channel ends the command if it has not ended: a transport that
/// can, ends the process, and every transport closes the channel.
pub trait Channel: Send {
    /// The next event, waiting at most `wait`, or forever for `None`. Gives
    /// `None` if nothing came in time. After [`Event::Exit`] or
    /// [`Event::Lost`] nothing follows.
    fn next(&mut self, wait: Option<Duration>) -> Option<Event>;

    /// Lets the command run to its end, without a reader.
    fn detach(self: Box<Self>) {}

    /// The same for a command that is about to end: the connection stays open
    /// for it for a short time.
    fn leave(self: Box<Self>) {
        self.detach();
    }
}

/// Whether a start must end now: the code of the reason, or `None` to go on.
/// For a call with a [`Watch`] it is [`Watch::stop`].
pub type Stop<'a> = dyn Fn() -> Option<Code> + 'a;

/// How often a wait for a machine looks at the deadline and the
/// cancellation.
pub(crate) const POLL: Duration = Duration::from_millis(20);

/// A way to start commands on a machine: the part of `ssh` and `sudo` that
/// differs (design/runtime.md, section 4.3).
pub trait Transport: Send + Sync {
    /// Starts `command`, whose first element names the program, and copies
    /// `input` to its standard input. The elements are fixed texts that hold
    /// no value of a scenario.
    ///
    /// A transport that waits for the machine has a limit of its own for the
    /// wait, and asks `stop` again and again while it waits. When `stop`
    /// gives a code, the start fails with it and the progress `NotStarted`.
    fn start(
        &self,
        command: &[String],
        input: Input,
        stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure>;

    /// Opens a TCP connection from the machine, as [`Network::connect`]
    /// describes it.
    fn connect(
        &self,
        _host: &str,
        _port: u16,
        _limit: Duration,
        _watch: &Watch<'_>,
    ) -> Result<Box<dyn Connection>, Failure> {
        Err(unsupported("behind this transport", "network operations"))
    }

    /// The failure of a command whose shell never reported that it started:
    /// how it ended, and what it wrote to its standard error.
    fn refused(&self, exit: Option<Exit>, said: &str) -> Failure {
        Failure::new(
            Code::START_FAILED,
            Progress::NotStarted,
            with_said(
                say!("the shell sh of the machine {} before it ran", how(exit)),
                said,
            ),
        )
    }
}

impl<T: Transport + ?Sized> Transport for Arc<T> {
    fn start(
        &self,
        command: &[String],
        input: Input,
        stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure> {
        (**self).start(command, input, stop)
    }

    fn connect(
        &self,
        host: &str,
        port: u16,
        limit: Duration,
        watch: &Watch<'_>,
    ) -> Result<Box<dyn Connection>, Failure> {
        (**self).connect(host, port, limit, watch)
    }

    fn refused(&self, exit: Option<Exit>, said: &str) -> Failure {
        (**self).refused(exit, said)
    }
}

/// A machine behind a transport.
pub struct Posix {
    name: String,
    transport: Arc<dyn Transport>,
    kernel: Option<String>,
    /// What the machine said about its network.
    network: Mutex<Option<NetSettings>>,
    /// What the machine said about the start of its system.
    system: Mutex<Option<String>>,
    /// Whether the machine said that it cannot keep a process, for one
    /// whose outputs are public and for one whose outputs are not.
    unkept: [AtomicBool; 2],
}

impl Posix {
    /// The machine with the name `name` behind `transport`.
    pub fn new(name: &str, transport: Arc<dyn Transport>) -> Posix {
        Posix {
            name: name.to_owned(),
            transport,
            kernel: None,
            network: Mutex::new(None),
            system: Mutex::new(None),
            unkept: [AtomicBool::new(false), AtomicBool::new(false)],
        }
    }

    /// A text that is new at every start of the system of the machine, or
    /// an empty one if the machine has none. Every failure has the outcome
    /// notStarted.
    fn system(&self, watch: &Watch<'_>) -> Result<String, Failure> {
        let known = || self.system.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(system) = known().clone() {
            return Ok(system);
        }
        let system = match self.run(SYSTEM, Script::new(), empty(), watch) {
            Ok(done) => text(&done.stdout).trim().to_owned(),
            Err(failure)
                if matches!(
                    failure.code,
                    Code::CONNECTION_LOST | Code::TIMEOUT | Code::CANCELED
                ) =>
            {
                return Err(failure.before_start());
            }
            // Only the word of the machine is missing.
            Err(_) => String::new(),
        };
        Ok(known().get_or_insert(system).clone())
    }

    /// Runs the program of `request` so that it outlives the connection, or
    /// gives `None` if the machine cannot do that. Nothing started then.
    fn exec_kept(
        &self,
        request: &ExecRequest,
        keep: &Keep,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<Option<ExecResult>, Failure> {
        let unkept = &self.unkept[usize::from(keep.private)];
        if unkept.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let kept = keep::begin(keep, self.system(watch)?, request.program());
        let script = self.script(request, None)?;
        let script = with_kept(script, &kept).finish(&format!("{KEEP}{EXEC}"));
        let call =
            Call::start_kept(&*self.transport, &script, kept, watch).map_err(|lost| lost.0)?;
        let result = call.exec_kept(&*self.transport, watch, watch, output)?;
        if result.is_none() {
            unkept.store(true, Ordering::Relaxed);
        }
        Ok(result)
    }

    /// The machine with the name of its kernel, which its session type
    /// read when the session opened, as [`Posix::read_kernel`] does.
    #[must_use]
    pub fn with_kernel(mut self, kernel: &str) -> Posix {
        self.kernel = Some(kernel.to_owned());
        self
    }

    /// Reads the name of the kernel of the machine with `uname -s`, for a
    /// session type that reads it in its try (sessions.md, section 4.2).
    /// A machine that gives no name fails with `RCL5307`. A read that does
    /// not end before the deadline of `watch`, or whose connection is lost,
    /// fails with `RCL5301`, which may be tried again. Every failure has
    /// the outcome notStarted: the session is not open yet.
    pub fn read_kernel(&self, watch: &Watch<'_>) -> Result<String, Failure> {
        let not_named = |why: Message| {
            Failure::new(
                Code::SYSTEM_MISMATCH,
                Progress::NotStarted,
                say!(
                    "the machine {} did not name its system: {}",
                    public(&self.name),
                    why
                ),
            )
        };
        let done =
            self.run(KERNEL, Script::new(), empty(), watch)
                .map_err(|failure| match failure.code {
                    Code::SYSTEM_MISMATCH => not_named(failure.message),
                    Code::CONNECTION_LOST | Code::TIMEOUT | Code::CANCELED => Failure::new(
                        Code::HOST_UNREACHABLE,
                        Progress::NotStarted,
                        say!(
                            "the machine {} did not name its system in time: {}",
                            public(&self.name),
                            failure.message
                        ),
                    ),
                    _ => Failure {
                        progress: Progress::NotStarted,
                        ..failure
                    },
                })?;
        let out = text(&done.stdout);
        match out.lines().next().map(str::trim) {
            Some(name) if !name.is_empty() => Ok(name.to_owned()),
            _ => Err(not_named("uname -s printed nothing".into())),
        }
    }

    /// Runs a script of a call that is not `exec` or `read` to its end, or
    /// ends it at the limits of `watch`.
    fn run(
        &self,
        body: &str,
        script: Script,
        input: Input,
        watch: &Watch<'_>,
    ) -> Result<Done, Failure> {
        let script = script.finish(body);
        let call = Call::start(&*self.transport, &script, input, Kind::Plain, watch)?;
        call.finish(&*self.transport, watch)
    }

    /// Starts the program of `request` with `input` as its standard input,
    /// or with the file `from` of the machine. Gives its name for messages.
    fn program(
        &self,
        request: &ExecRequest,
        from: Option<&str>,
        input: Input,
        watch: &Watch<'_>,
    ) -> Result<(Message, Call), Failure> {
        let script = self.script(request, from)?.finish(EXEC);
        let call = Call::start(&*self.transport, &script, input, Kind::Program, watch)?;
        Ok((request.program(), call))
    }

    /// The variables of `exec.sh` for `request`, with the file `from` of the
    /// machine as the input.
    fn script(&self, request: &ExecRequest, from: Option<&str>) -> Result<Script, Failure> {
        let Some(name) = request.cmd.first() else {
            return Err(Failure::new(
                Code::PROGRAM_NOT_FOUND,
                Progress::NotStarted,
                "the command is empty",
            ));
        };
        let mut script = Script::new();
        script.var("rcl_prog", name);
        if let Some(dir) = &request.workdir {
            script.var("rcl_dir", &relative(dir));
        }
        let mut assignments = String::new();
        for (key, value) in &request.env {
            settable(key)?;
            assignments.push_str(key);
            assignments.push('=');
            assignments.push_str(&quote(value));
            assignments.push(' ');
        }
        if let Some((_, path)) = request.env.iter().rev().find(|(k, _)| k == "PATH") {
            script.var("rcl_haspath", "1");
            script.var("rcl_path", path);
        }
        script.var("rcl_env", &assignments);
        script.args(&request.cmd[1..]);
        for value in request.cmd.iter().chain(request.env.iter().map(|(_, v)| v)) {
            no_nul(value)?;
        }
        if let Some(path) = from {
            no_nul(path)?;
            script.var("rcl_in", &operand(path));
        }
        Ok(script)
    }

    /// Opens a regular file: its size, and a reader of its content.
    fn content(&self, path: &str, watch: &Watch<'_>) -> Result<(u64, Reader<'static>), Failure> {
        let mut script = Script::new();
        script.var("rcl_p", &operand(path));
        let call = Call::start(
            &*self.transport,
            &script.finish(READ),
            empty(),
            Kind::Content,
            watch,
        )?;
        let (size, reader) = call
            .reader(Arc::clone(&self.transport), watch)
            .map_err(|f| about(f, path))?;
        let size = text(&size).trim_end().parse().ok();
        Ok((size.ok_or_else(|| unreadable(path))?, reader))
    }

    /// Asks the machine for its network settings with the script `net.sh`.
    fn ask(&self, watch: &Watch<'_>) -> Result<NetSettings, Failure> {
        let mut script = Script::new();
        script.var("rcl_names", &PROXY_VARIABLES.join(" "));
        script.var("rcl_stores", &CERTIFICATE_STORES.join(" "));
        let call = Call::start(
            &*self.transport,
            &script.finish(NET),
            empty(),
            Kind::Content,
            watch,
        )?;
        let (head, content) = call.reader(Arc::clone(&self.transport), watch)?;
        let variables = head
            .split(|b| *b == b'\n')
            .filter_map(|line| {
                let (name, value) = std::str::from_utf8(line).ok()?.split_once('=')?;
                Some((name.to_owned(), value.to_owned()))
            })
            .collect();
        let mut store = Vec::new();
        let mut content = content.take(STORE_MAX);
        let mut piece = vec![0; 1 << 16];
        loop {
            if let Some(code) = watch.stop() {
                return Err(not_started(code));
            }
            match content.read(&mut piece) {
                Ok(0) => break,
                Ok(n) => store.extend_from_slice(&piece[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => match Failure::from_io(e) {
                    Ok(failure) if failure.code == Code::CONNECTION_LOST => return Err(failure),
                    // A store that cannot be read to its end gives what was
                    // read, as on the machine of the program.
                    _ => break,
                },
            }
        }
        Ok(NetSettings { variables, store })
    }

    /// Describes `path` as the script `stat.sh` gives it.
    fn entry(&self, path: &str, watch: &Watch<'_>) -> Result<Option<Entry>, Failure> {
        let mut script = Script::new();
        script.var("rcl_p", &operand(entry_path(path)));
        let done = self
            .run(STAT, script, empty(), watch)
            .map_err(|f| about(f, path))?;
        let line = text(&done.stdout);
        let line = line.trim_end_matches('\n');
        if line == "none" {
            return Ok(None);
        }
        Entry::parse(line).map(Some).ok_or_else(|| unreadable(path))
    }
}

impl Network for Posix {
    fn connect(
        &self,
        host: &str,
        port: u16,
        limit: Duration,
        watch: &Watch<'_>,
    ) -> Result<Box<dyn Connection>, Failure> {
        self.transport.connect(host, port, limit, watch)
    }

    /// The lock is not held during the question, so that each step ends at
    /// its own deadline. Two steps that need the settings first at the same
    /// time both ask.
    fn settings(&self, watch: &Watch<'_>) -> Result<NetSettings, Failure> {
        let known = || self.network.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(settings) = known().clone() {
            return Ok(settings);
        }
        let settings = self.ask(watch).map_err(|failure| Failure {
            progress: Progress::NotStarted,
            ..failure
        })?;
        Ok(known().get_or_insert(settings).clone())
    }
}

impl Machine for Posix {
    fn name(&self) -> &str {
        &self.name
    }

    fn network(&self) -> Result<Route<'_>, Failure> {
        Ok(Route::Session(self))
    }

    fn kernel(&self) -> Option<&str> {
        self.kernel.as_deref()
    }

    fn exec(
        &self,
        request: &ExecRequest,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        if let Some(keep) = &request.keep
            && let Some(result) = self.exec_kept(request, keep, watch, output)?
        {
            return Ok(result);
        }
        let input: Input = Box::new(Cursor::new(request.stdin.clone()));
        let (name, call) = self.program(request, None, input, watch)?;
        call.exec(&*self.transport, &name, None, watch, output)
    }

    fn resume(
        &self,
        kept: Kept,
        watch: &Watch<'_>,
        late: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let mut kept = kept;
        kept.calls += 1;
        let mut script = with_kept(Script::new(), &kept);
        script.var("rcl_o1", &kept.stdout.len().to_string());
        script.var("rcl_o2", &kept.stderr.len().to_string());
        let script = script.finish(&format!("{KEEP}{ATTACH}"));
        match Call::start_kept(&*self.transport, &script, kept, late) {
            Ok(call) => call
                .exec_kept(&*self.transport, watch, late, output)?
                .ok_or_else(|| unsupported(&self.name, "exec.resume")),
            Err(lost) => {
                let (failure, kept) = *lost;
                Ok(match failure.code {
                    Code::CONNECTION_LOST => {
                        ExecResult::lost(Kept::default(), failure.code, Fate::Kept(Box::new(kept)))
                    }
                    code => ExecResult::lost(kept, code, Fate::Away(failure.message)),
                })
            }
        }
    }

    fn exec_from(
        &self,
        request: &ExecRequest,
        input: Source<'static>,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        match input {
            Source::File(path) => {
                let (name, call) = self.program(request, Some(&path), empty(), watch)?;
                call.exec(&*self.transport, &name, None, watch, output)
            }
            Source::Reader(reader) => {
                let feed = Feed::default();
                let result = self
                    .program(request, None, Box::new(feed.input(reader)), watch)
                    .and_then(|(name, call)| {
                        call.exec(&*self.transport, &name, Some(&feed), watch, output)
                    });
                // The process is gone, or it cannot be waited for any longer.
                feed.over();
                result
            }
        }
    }

    fn stat(&self, path: &str, watch: &Watch<'_>) -> Result<Option<FileInfo>, Failure> {
        Ok(self.entry(path, watch)?.map(|e| e.info(path)))
    }

    fn list(&self, path: &str, watch: &Watch<'_>) -> Result<Vec<FileInfo>, Failure> {
        let mut script = Script::new();
        script.var("rcl_p", &operand(path));
        let done = self
            .run(LIST, script, empty(), watch)
            .map_err(|f| about(f, path))?;
        let mut infos = Vec::new();
        let mut rest = &done.stdout[..];
        while !rest.is_empty() {
            let Some(nul) = rest.iter().position(|b| *b == 0) else {
                return Err(unreadable(path));
            };
            let name = &rest[..nul];
            rest = &rest[nul + 1..];
            let end = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
            let line = text(&rest[..end]);
            rest = rest.get(end + 1..).unwrap_or_default();
            if line == "gone" {
                continue;
            }
            let Ok(name) = std::str::from_utf8(name) else {
                return Err(Failure::new(
                    Code::NOT_TEXT,
                    Progress::Completed,
                    say!(
                        "{} holds a name that is not valid UTF-8: {}",
                        subject(path),
                        subject(String::from_utf8_lossy(name))
                    ),
                ));
            };
            let entry = Entry::parse(&line).ok_or_else(|| unreadable(path))?;
            let full = if path.ends_with('/') {
                format!("{path}{name}")
            } else {
                format!("{path}/{name}")
            };
            let mut info = entry.info(&full);
            name.clone_into(&mut info.name);
            infos.push(info);
        }
        infos.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(infos)
    }

    fn read<'w>(
        &self,
        path: &str,
        watch: &Watch<'w>,
    ) -> Result<Box<dyn Read + Send + 'w>, Failure> {
        let (_, reader) = self.content(path, watch)?;
        Ok(Box::new(reader.within(watch)))
    }

    fn open(&self, path: &str, watch: &Watch<'_>) -> Result<(u64, Box<dyn Read + Send>), Failure> {
        let (size, reader) = self.content(path, watch)?;
        Ok((size, Box::new(reader)))
    }

    fn write(&self, request: &WriteRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        write(self, request, None, watch)
    }

    fn write_from(
        &self,
        request: &WriteRequest,
        content: Source<'_>,
        watch: &Watch<'_>,
    ) -> Result<Written, Failure> {
        write(self, request, Some(content), watch)
    }

    fn directory(&self, request: &DirectoryRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        let path = &request.path;
        if let Some(entry) = self.entry(path, watch).map_err(Failure::before_change)? {
            return self
                .existing_directory(request, &entry, watch)
                .map(Written::from);
        }
        let mut script = Script::new();
        script.var("rcl_p", &operand(entry_path(path)));
        script.owner(request.owner.as_deref(), request.group.as_deref())?;
        let width = if request.full_mode { 5 } else { 4 };
        script.var(
            "rcl_mode",
            &format!("{:0width$o}", request.mode.unwrap_or(0o755)),
        );
        let done = self
            .run(MKDIR, script, empty(), watch)
            .map_err(|f| about(f, path))?;
        // Another writer made something at the path since the look. Before
        // that the script can have made directories on the way.
        let found = text(&done.stdout);
        let changed = found.trim_end() != "found 0";
        let warnings = done
            .warnings
            .into_iter()
            .map(|(kind, reason)| match kind.as_str() {
                "label" => unlabeled(path, &reason),
                _ => say!(
                    "a directory on the way to {} did not get the SELinux label of its path: {}",
                    subject(path),
                    reason
                ),
            })
            .collect();
        if !found.starts_with("found ") {
            return Ok(Written { changed, warnings });
        }
        let set = self.entry(path, watch).and_then(|entry| match entry {
            Some(entry) => self.existing_directory(request, &entry, watch),
            None => Err(about(
                Failure::new(
                    Code::FILE_ERROR,
                    Progress::Completed,
                    "cannot be created: another program makes it and removes it",
                ),
                path,
            )),
        });
        set.map(|set| Written {
            changed: changed || set,
            warnings,
        })
        .map_err(|f| f.after_change(changed))
    }

    fn remove(&self, path: &str, removal: Removal, watch: &Watch<'_>) -> Result<bool, Failure> {
        let path = match removal {
            Removal::File => path,
            Removal::Directory => entry_path(path),
        };
        let mut script = Script::new();
        script.var("rcl_p", &operand(path));
        script.var(
            "rcl_k",
            match removal {
                Removal::File => "file",
                Removal::Directory => "dir",
            },
        );
        let done = self
            .run(REMOVE, script, empty(), watch)
            .map_err(|f| about(f, path))?;
        Ok(text(&done.stdout).trim_end() == "removed")
    }

    fn create(&self, request: &CreateRequest, watch: &Watch<'_>) -> Result<Created, Failure> {
        self.create_file(request, watch)
    }

    fn link(&self, path: &str, target: &str, watch: &Watch<'_>) -> Result<Written, Failure> {
        no_nul(target)?;
        let mut script = Script::new();
        script.var("rcl_p", &operand(path));
        script.var("rcl_to", target);
        let done = self
            .run(LINK, script, empty(), watch)
            .map_err(|f| about(f, path))?;
        Ok(Written {
            changed: text(&done.stdout).trim_end() == "changed",
            warnings: done
                .warnings
                .iter()
                .map(|(_, reason)| unlabeled(path, reason))
                .collect(),
        })
    }

    fn boot_id(&self, watch: &Watch<'_>) -> Result<String, Failure> {
        let mut script = Script::new();
        script.var("rcl_p", &self.name);
        let done = self.run(BOOT_ID, script, empty(), watch).map_err(cut_off)?;
        Ok(text(&done.stdout).trim_end().to_owned())
    }

    fn reboot(&self, watch: &Watch<'_>) -> Result<(), Failure> {
        let mut script = Script::new();
        script.var("rcl_p", &self.name);
        match self.run(REBOOT, script, empty(), watch) {
            Ok(_) => Ok(()),
            // The script knows that nothing started only when the machine
            // has no program for it.
            Err(f) if f.progress == Progress::Completed => Err(Failure {
                progress: if f.code == Code::START_FAILED {
                    Progress::NotStarted
                } else {
                    Progress::Unknown
                },
                ..f
            }),
            Err(f) => Err(cut_off(f)),
        }
    }
}

impl Posix {
    /// `create` (operations.md, section 5.2) with the script `create.sh`.
    fn create_file(&self, request: &CreateRequest, watch: &Watch<'_>) -> Result<Created, Failure> {
        let path = &request.path;
        let mut script = Script::new();
        script.var("rcl_p", &operand(path));
        script.var("rcl_size", &request.content.len().to_string());
        script.owner(request.owner.as_deref(), request.group.as_deref())?;
        script.var("rcl_mode", &format!("{:04o}", request.mode));
        let input: Input = Box::new(Cursor::new(request.content.clone()));
        let done = self
            .run(CREATE, script, input, watch)
            .map_err(|f| about(f, path))?;
        if let Some(content) = done.stdout.strip_prefix(b"exists\n") {
            return Ok(Created::Exists(content.to_vec()));
        }
        if done.stdout != b"new\n" {
            return Err(unreadable(path));
        }
        let dir = parent(path);
        Ok(Created::New {
            content: request.content.clone(),
            warnings: done
                .warnings
                .into_iter()
                .map(|(kind, reason)| match kind.as_str() {
                    "label" => unlabeled(path, &reason),
                    _ => unflushed(dir, path, &reason),
                })
                .collect(),
        })
    }

    /// Gives the directory `entry`, which is at the path of `request`, its
    /// owner, its group and its mode, and says whether that changed something.
    fn existing_directory(
        &self,
        request: &DirectoryRequest,
        entry: &Entry,
        watch: &Watch<'_>,
    ) -> Result<bool, Failure> {
        let path = &request.path;
        if entry.kind != FileKind::Directory {
            return Err(wrong_kind(path, entry.kind, "a directory"));
        }
        let change = Change::of(
            entry,
            request.owner.as_deref(),
            request.group.as_deref(),
            request.mode,
            request.mode_bits(),
        );
        if change.is_none() {
            return Ok(false);
        }
        self.attributes(path, &change, watch)?;
        Ok(true)
    }

    /// Gives an entry the owner, the group and the mode of `change`.
    fn attributes(&self, path: &str, change: &Change, watch: &Watch<'_>) -> Result<(), Failure> {
        let mut script = Script::new();
        script.var("rcl_p", &operand(path));
        script.owner(change.owner.as_deref(), change.group.as_deref())?;
        script.var("rcl_mode", change.mode.as_deref().unwrap_or_default());
        self.run(ATTRS, script, empty(), watch)
            .map_err(|f| about(f, path))?;
        Ok(())
    }
}

/// `write` (operations.md, section 4.2): look at the target, compare, and
/// then set the attributes in place or replace the file. The content is
/// that of `source`, if there is one, and otherwise that of the request.
fn write(
    machine: &Posix,
    request: &WriteRequest,
    source: Option<Source<'_>>,
    watch: &Watch<'_>,
) -> Result<Written, Failure> {
    let path = &request.path;
    let given = request.content.as_ref().filter(|_| source.is_none());
    let size = given.map_or_else(|| "-1".to_owned(), |c| c.len().to_string());
    let mut script = Script::new();
    script.var("rcl_p", &operand(path));
    script.var("rcl_size", &size);
    let done = machine
        .run(LOOK, script, empty(), watch)
        .map_err(|f| about(f, path).before_change())?;
    let look = Look::parse(&done.stdout).ok_or_else(|| unreadable(path))?;
    let target = look.target.as_str();
    match &look.entry {
        None if !look.directory => {
            return Err(Failure::new(
                Code::FILE_NOT_FOUND,
                Progress::Completed,
                say!("the directory of {} does not exist", subject(target)),
            ));
        }
        Some(old) if old.kind != FileKind::File => {
            return Err(wrong_kind(target, old.kind, "a regular file"));
        }
        _ => {}
    }
    let Some(source) = source else {
        return replace(
            machine,
            request,
            &look,
            given.map(|c| Content::Bytes(c)),
            watch,
        );
    };
    if request.compare {
        return Ok(Written {
            changed: true,
            warnings: Vec::new(),
        });
    }
    let new = machine.receive(target, source, watch)?;
    replace(machine, request, &look, Some(Content::New(&new)), watch).map_err(|mut failure| {
        // The call that takes the new file may not have started.
        failure.untouched &= machine.discard(&new);
        failure
    })
}

/// Where the file that takes the place of a target gets its content.
#[derive(Clone, Copy)]
enum Content<'a> {
    /// From the call that writes it.
    Bytes(&'a [u8]),
    /// From the new file that an earlier call made.
    New(&'a Received),
}

/// The part of `write` after the look at the target: gives it the
/// attributes, or the content too if it has another one. Without a content
/// only the attributes count.
fn replace(
    machine: &Posix,
    request: &WriteRequest,
    look: &Look,
    content: Option<Content<'_>>,
    watch: &Watch<'_>,
) -> Result<Written, Failure> {
    let path = &request.path;
    let target = look.target.as_str();
    let linked = target != operand(path);
    let unchanged = Written::default();
    let changed = Written {
        changed: true,
        warnings: Vec::new(),
    };
    let Some(old) = &look.entry else {
        let Some(content) = content else {
            return Err(Failure::new(
                Code::FILE_NOT_FOUND,
                Progress::Completed,
                say!("nothing has the path {}", subject(path)),
            ));
        };
        if request.compare {
            return Ok(changed);
        }
        let mode = request
            .mode
            .unwrap_or(if request.sensitive { 0o600 } else { 0o644 });
        let new = New {
            target,
            old: None,
            owner: request.owner.clone(),
            group: request.group.clone(),
            mode,
        };
        return new.write(machine, content, request, None, watch);
    };
    let same = match content {
        None => true,
        Some(Content::Bytes(bytes)) => look.content.as_deref() == Some(bytes),
        Some(Content::New(new)) => {
            new.size == old.size
                && machine
                    .same(new, target, watch)
                    .map_err(Failure::before_change)?
        }
    };
    if same {
        if let Some(Content::New(new)) = content {
            machine.discard(new);
        }
        let change = Change::of(
            old,
            request.owner.as_deref(),
            request.group.as_deref(),
            request.mode,
            0o7777,
        );
        if change.is_none() {
            return Ok(unchanged);
        }
        if !request.compare {
            machine.attributes(target, &change, watch)?;
        }
        return Ok(changed);
    }
    if request.compare {
        return Ok(changed);
    }
    let new = New {
        target,
        old: Some(old),
        owner: Some(request.owner.clone().unwrap_or_else(|| old.uid.to_string())),
        group: Some(request.group.clone().unwrap_or_else(|| old.gid.to_string())),
        mode: request.mode.unwrap_or(old.mode & 0o7777),
    };
    let backup = request.backup.as_deref().map(|path| Backup {
        path,
        owner: if linked {
            String::new()
        } else {
            format!("{}:{}", old.uid, old.gid)
        },
        mode: if linked { 0o600 } else { old.mode & 0o777 },
    });
    let content = content.unwrap_or(Content::Bytes(&[]));
    new.write(machine, content, request, backup, watch)
}

/// A copy of the old content for `backup`.
struct Backup<'a> {
    path: &'a str,
    /// The user and the group of the old file as IDs, or empty if the copy
    /// stays with the user of the session.
    owner: String,
    /// The mode for this owner and this group, without a bit above `0o777`.
    mode: u32,
}

/// A file that takes the place of `target`.
struct New<'a> {
    target: &'a str,
    old: Option<&'a Entry>,
    owner: Option<String>,
    group: Option<String>,
    mode: u32,
}

impl New<'_> {
    fn write(
        &self,
        machine: &Posix,
        content: Content<'_>,
        request: &WriteRequest,
        backup: Option<Backup<'_>>,
        watch: &Watch<'_>,
    ) -> Result<Written, Failure> {
        let target = self.target;
        let mut script = Script::new();
        script.var("rcl_p", target);
        script.var("rcl_old", if self.old.is_some() { "1" } else { "0" });
        let input = match content {
            Content::Bytes(bytes) => {
                script.var("rcl_size", &bytes.len().to_string());
                Box::new(Cursor::new(bytes.to_vec()))
            }
            Content::New(new) => {
                script.var("rcl_new", &new.path);
                script.var("rcl_size", &new.size.to_string());
                empty()
            }
        };
        script.owner(self.owner.as_deref(), self.group.as_deref())?;
        script.var("rcl_mode", &format!("{:04o}", self.mode));
        if let Some(cmd) = &request.validate {
            for arg in cmd {
                no_nul(arg)?;
            }
            script.var("rcl_val", "1");
            script.args(cmd);
        }
        if let (Some(backup), Some(old)) = (&backup, self.old) {
            no_nul(backup.path)?;
            script.var("rcl_bk", &operand(backup.path));
            script.var("rcl_bkown", &backup.owner);
            script.var("rcl_bkmode", &format!("{:04o}", backup.mode));
            script.var("rcl_osize", &old.size.to_string());
        }
        let done = machine
            .run(WRITE, script, input, watch)
            .map_err(|f| match f.code {
                Code::VALIDATION_FAILED => Failure {
                    message: say!("{} {}", request.validating(), f.message),
                    ..f
                },
                _ => about(f, target),
            })?;
        let dir = parent(target);
        let mut warnings = Vec::new();
        for (kind, reason) in done.warnings {
            let backup = backup.as_ref().map_or("", |b| b.path);
            warnings.push(match kind.as_str() {
                "label" => unlabeled(target, &reason),
                "label-backup" => unlabeled(backup, &reason),
                "sync-backup" => unflushed(parent(backup), backup, &reason),
                _ => unflushed(dir, target, &reason),
            });
        }
        Ok(Written {
            changed: true,
            warnings,
        })
    }
}

/// What the script `look.sh` found.
struct Look {
    /// The path after the links at its end.
    target: String,
    /// The entry there, if there is one.
    entry: Option<Entry>,
    /// Whether the directory of the target exists, when nothing is there.
    directory: bool,
    /// The content, if the target is a regular file of the size asked for.
    content: Option<Vec<u8>>,
}

impl Look {
    fn parse(out: &[u8]) -> Option<Look> {
        let nul = out.iter().position(|b| *b == 0)?;
        let target = String::from_utf8(out[..nul].to_vec()).ok()?;
        let rest = &out[nul + 1..];
        let end = rest.iter().position(|b| *b == b'\n')?;
        let line = std::str::from_utf8(&rest[..end]).ok()?;
        let rest = &rest[end + 1..];
        match line {
            "dir" | "nodir" => Some(Look {
                target,
                entry: None,
                directory: line == "dir",
                content: None,
            }),
            _ => {
                let entry = Entry::parse(line)?;
                let content = rest.strip_prefix(b"content\n").map(<[u8]>::to_vec);
                Some(Look {
                    target,
                    entry: Some(entry),
                    directory: true,
                    content,
                })
            }
        }
    }
}

/// An entry as the line of `rcl_stat` describes it.
#[derive(Clone, Debug)]
struct Entry {
    kind: FileKind,
    /// The mode with the kind.
    mode: u32,
    size: u64,
    modified: i64,
    uid: u32,
    gid: u32,
    user: String,
    group: String,
}

impl Entry {
    /// Reads `g MODE SIZE MTIME uid:gid:user:group`, with the mode in
    /// hexadecimal, or the same with `b` and the mode in octal.
    fn parse(line: &str) -> Option<Entry> {
        let mut fields = line.splitn(5, ' ');
        let radix = match fields.next()? {
            "g" => 16,
            "b" => 8,
            _ => return None,
        };
        let mode = u32::from_str_radix(fields.next()?, radix).ok()?;
        let size = fields.next()?.parse().ok()?;
        let modified = fields.next()?.parse().ok()?;
        let mut ids = fields.next()?.splitn(4, ':');
        let uid = ids.next()?.parse().ok()?;
        let gid = ids.next()?.parse().ok()?;
        let user = ids.next()?.to_owned();
        let group = ids.next()?.to_owned();
        let kind = match mode & 0o170_000 {
            0o100_000 => FileKind::File,
            0o040_000 => FileKind::Directory,
            0o120_000 => FileKind::Link,
            _ => FileKind::Other,
        };
        Some(Entry {
            kind,
            mode,
            size,
            modified,
            uid,
            gid,
            user,
            group,
        })
    }

    fn info(&self, path: &str) -> FileInfo {
        let entry = entry_path(path);
        FileInfo {
            name: entry.rsplit('/').next().unwrap_or_default().to_owned(),
            path: path.to_owned(),
            kind: self.kind,
            size: if self.kind == FileKind::File {
                self.size
            } else {
                0
            },
            modified: self.modified,
            mode: self.mode & 0o7777,
        }
    }

    fn owned_by(&self, owner: &str) -> bool {
        match owner.parse::<u32>() {
            Ok(id) if owner.bytes().all(|b| b.is_ascii_digit()) => id == self.uid,
            _ => owner == self.user,
        }
    }

    fn in_group(&self, group: &str) -> bool {
        match group.parse::<u32>() {
            Ok(id) if group.bytes().all(|b| b.is_ascii_digit()) => id == self.gid,
            _ => group == self.group,
        }
    }
}

/// The changes that give an entry an owner, a group and a mode.
struct Change {
    /// The owner and the group, if they differ.
    owner: Option<String>,
    group: Option<String>,
    /// The argument of `chmod`, if the mode differs or `chown` runs, which
    /// can clear the set-user-ID and set-group-ID bits.
    mode: Option<String>,
}

impl Change {
    /// Compares `entry` with what a call asks for. `bits` are the bits of
    /// the mode that count; the others are kept.
    fn of(
        entry: &Entry,
        owner: Option<&str>,
        group: Option<&str>,
        mode: Option<u32>,
        bits: u32,
    ) -> Change {
        let owner = owner.filter(|o| !entry.owned_by(o));
        let group = group.filter(|g| !entry.in_group(g));
        let old = entry.mode & bits;
        let want = mode.map_or(old, |m| m & bits);
        let chown = owner.is_some() || group.is_some();
        Change {
            owner: owner.map(str::to_owned),
            group: group.map(str::to_owned),
            mode: (chown || want != old).then(|| {
                // GNU chmod preserves a directory's set-ID bits with four
                // digits. A fifth digit makes clearing them explicit.
                let width = if entry.kind == FileKind::Directory && bits == 0o7777 {
                    5
                } else {
                    4
                };
                format!("{:0width$o}", (entry.mode & 0o7777 & !bits) | want)
            }),
        }
    }

    fn is_none(&self) -> bool {
        // A new owner or group always comes with the mode.
        self.mode.is_none()
    }
}

/// A script for one call: the prelude, the values of the call as variables,
/// and the script of the call.
struct Script {
    text: String,
}

impl Script {
    fn new() -> Script {
        let mut script = Script {
            text: String::new(),
        };
        script.code(PRELUDE);
        script
    }

    /// Adds a script of this module without the lines of its comments. The
    /// shell reads the script byte by byte.
    fn code(&mut self, script: &str) {
        for line in script.split_inclusive('\n') {
            if !line.trim_start().starts_with('#') {
                self.text.push_str(line);
            }
        }
    }

    /// Sets the variable `name` to `value`.
    fn var(&mut self, name: &str, value: &str) {
        self.text.push_str(name);
        self.text.push('=');
        self.text.push_str(&quote(value));
        self.text.push('\n');
    }

    /// Sets the owner and the group that an entry gets. No machine has a
    /// name that is empty or holds a colon, which `chown` would take for the
    /// end of the owner.
    fn owner(&mut self, owner: Option<&str>, group: Option<&str>) -> Result<(), Failure> {
        for (what, var, name) in [("user", "rcl_user", owner), ("group", "rcl_group", group)] {
            if name.is_some_and(|n| n.is_empty() || n.contains(':')) {
                return Err(Failure::new(
                    Code::FILE_ERROR,
                    Progress::Completed,
                    say!(
                        "the machine does not know the {} {}",
                        public(what),
                        public(format_args!("{:?}", name.unwrap_or("")))
                    ),
                ));
            }
            self.var(var, name.unwrap_or_default());
        }
        Ok(())
    }

    /// Sets the positional parameters.
    fn args(&mut self, args: &[String]) {
        self.text.push_str("set --");
        for arg in args {
            self.text.push(' ');
            self.text.push_str(&quote(arg));
        }
        self.text.push('\n');
    }

    fn finish(mut self, body: &str) -> String {
        self.code(body);
        if !self.text.ends_with('\n') {
            self.text.push('\n');
        }
        self.text
    }
}

/// `script` with the variables of `keep.sh`.
fn with_kept(mut script: Script, kept: &Kept) -> Script {
    script.var("rcl_keep", &kept.dir);
    script.var("rcl_token", &kept.token);
    script.var("rcl_call", &kept.calls.to_string());
    script.var("rcl_secs", &kept.hold.as_secs().to_string());
    script
}

/// A word of the shell with the text `s`.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A path that no program takes for an option.
fn operand(path: &str) -> String {
    if path.starts_with('-') {
        format!("./{path}")
    } else {
        path.to_owned()
    }
}

/// A working directory that `cd` does not look up in `CDPATH`.
fn relative(dir: &str) -> String {
    if dir.starts_with('/') || dir.starts_with("./") || dir.starts_with("../") {
        dir.to_owned()
    } else {
        format!("./{dir}")
    }
}

/// The path without the slashes at its end, which would make the system
/// follow a link at its end; `/` stays.
fn entry_path(path: &str) -> &str {
    let entry = path.trim_end_matches('/');
    if entry.is_empty() && !path.is_empty() {
        "/"
    } else {
        entry
    }
}

/// The directory of a path, `.` for a bare name.
fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(i) => &path[..i],
        None => ".",
    }
}

/// Variables that the shell does not let a script set, or that mean
/// something to it, so that the program would not get the value.
const RESERVED: [&str; 19] = [
    "_",
    "BASHOPTS",
    "BASHPID",
    "BASH_ARGV0",
    "DIRSTACK",
    "EUID",
    "FUNCNAME",
    "GROUPS",
    "HISTCMD",
    "LINENO",
    "OPTIND",
    "PIPESTATUS",
    "PPID",
    "RANDOM",
    "SECONDS",
    "SHELLOPTS",
    "SRANDOM",
    "UID",
    "EPOCHREALTIME",
];

/// Fails for a variable that the shell cannot give to a program.
fn settable(name: &str) -> Result<(), Failure> {
    let mut chars = name.chars();
    let identifier = chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric());
    if identifier && !RESERVED.contains(&name) {
        return Ok(());
    }
    Err(Failure::new(
        Code::OPERATION_FAILED,
        Progress::NotStarted,
        // The names of a secret map are secret too, so this one is a quote.
        say!(
            "the shell of the machine cannot give the variable {} to a program: only a name of letters, digits and _ that the shell does not reserve works",
            format!("{name:?}")
        ),
    ))
}

fn no_nul(value: &str) -> Result<(), Failure> {
    if value.contains('\0') {
        return Err(Failure::new(
            Code::INVALID_ARGUMENT,
            Progress::NotStarted,
            "a value contains U+0000",
        ));
    }
    Ok(())
}

fn empty() -> Input {
    Box::new(std::io::empty())
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A failure whose text follows the path of the call.
fn about(failure: Failure, path: &str) -> Failure {
    if failure.code.0 / 100 != 52 {
        return failure;
    }
    Failure {
        message: say!("{} {}", subject(path), failure.message),
        ..failure
    }
}

/// The failure of a script of `reboot`: a system that goes down can end the
/// shell of the call before the connection, and the connection is lost with
/// it.
fn cut_off(failure: Failure) -> Failure {
    if failure.code != Code::FILE_ERROR || failure.progress != Progress::Unknown {
        return failure;
    }
    Failure {
        code: Code::CONNECTION_LOST,
        ..failure
    }
}

fn wrong_kind(path: &str, kind: FileKind, wanted: &str) -> Failure {
    let is = match kind {
        FileKind::File => "a regular file",
        FileKind::Directory => "a directory",
        FileKind::Link => "a symbolic link",
        FileKind::Other => "neither a file nor a directory",
    };
    Failure::new(
        Code::WRONG_FILE_KIND,
        Progress::Completed,
        say!(
            "{} is {}, not {}",
            subject(path),
            public(is),
            public(wanted)
        ),
    )
}

fn unreadable(path: &str) -> Failure {
    Failure::new(
        Code::FILE_ERROR,
        Progress::Completed,
        say!(
            "the machine described {} in a form that the runtime does not know",
            subject(path)
        ),
    )
}

/// A message with what a program wrote before it failed, as a quote.
fn with_said(mut message: Message, said: &str) -> Message {
    let said = said.trim();
    if !said.is_empty() {
        message.push(say!(": {}", said));
    }
    message
}

/// How a command ended, for a message.
fn how(exit: Option<Exit>) -> Message {
    match exit {
        Some(Exit::Code(n)) => say!("ended with the exit code {}", n),
        Some(Exit::Signal(n)) => say!("was ended by the signal {}", n),
        Some(Exit::Unknown) | None => "ended".into(),
    }
}

/// The warning that the directory `dir` of `path` was not flushed.
fn unflushed(dir: &str, path: &str, reason: &str) -> Message {
    say!(
        "the directory {} of {} was not flushed: {}",
        subject(dir),
        subject(path),
        reason
    )
}

/// The warning that `path` has no label.
fn unlabeled(path: &str, reason: &str) -> Message {
    say!(
        "{} did not get the SELinux label of its path: {}",
        subject(path),
        reason
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bootstrap_survives_another_login_shell() {
        for bad in ['\n', '!', '\''] {
            assert!(!BOOTSTRAP.contains(bad), "{bad:?}");
        }
        assert!(!BOOTSTRAP.contains("\\\\") && !BOOTSTRAP.contains("\\'"));
    }

    /// The signals of `kill.sh`, with functions in the place of what it
    /// starts. Only a group on macOS is stopped first, and only outside of
    /// `sudo` (rnclang/runtime#301).
    #[test]
    fn the_signals_that_end_a_process() {
        let rows = [
            ("Darwin", "", "-77", "TERM STOP KILL"),
            ("Darwin", "", "77", "TERM KILL"),
            ("Darwin", "501", "-77", "TERM KILL"),
            ("Linux", "", "-77", "TERM KILL"),
        ];
        for (kernel, sudo, target, want) in rows {
            let script = format!(
                "kill() {{ echo \"$*\"; }}; sleep() {{ :; }}; uname() {{ echo {kernel}; }}\n\
                 rcl_k={target}\n{KILL}"
            );
            let output = std::process::Command::new("sh")
                .args(["-c", &script])
                .env("SUDO_UID", sudo)
                .output()
                .unwrap();
            let want: String = want
                .split(' ')
                .map(|signal| format!("-{signal} {target}\n"))
                .collect();
            let name = format!("{kernel} {sudo} {target}");
            assert_eq!(String::from_utf8_lossy(&output.stdout), want, "{name}");
            assert!(output.status.success(), "{name}");
        }
    }

    #[test]
    fn lines_of_stat_in_both_forms() {
        let gnu = Entry::parse("g 81a4 12 1700000000 1000:100:alice:users").unwrap();
        assert_eq!(gnu.kind, FileKind::File);
        assert_eq!(gnu.mode & 0o7777, 0o644);
        assert_eq!((gnu.size, gnu.modified), (12, 1_700_000_000));
        assert_eq!((gnu.uid, gnu.gid), (1000, 100));
        assert!(gnu.owned_by("alice") && gnu.owned_by("1000") && !gnu.owned_by("bob"));
        assert!(gnu.in_group("users") && gnu.in_group("100"));
        let bsd = Entry::parse("b 40755 64 1 0:0:root:wheel").unwrap();
        assert_eq!(bsd.kind, FileKind::Directory);
        assert_eq!(bsd.mode & 0o7777, 0o755);
        let link = Entry::parse("g a1ff 7 1 0:0:root:root").unwrap();
        assert_eq!(link.kind, FileKind::Link);
        assert!(Entry::parse("x 1 2 3 4:5:a:b").is_none());
        assert!(Entry::parse("g 81a4 12").is_none());
    }

    #[test]
    fn a_change_keeps_the_bits_that_do_not_count() {
        let dir = Entry::parse("g 45ed 0 0 0:0:root:root").unwrap();
        assert_eq!(dir.mode & 0o7777, 0o2755);
        let same = Change::of(&dir, None, None, Some(0o755), 0o777);
        assert!(same.is_none());
        let other = Change::of(&dir, None, None, Some(0o700), 0o777);
        assert_eq!(other.mode.as_deref(), Some("2700"));
        let owner = Change::of(&dir, Some("alice"), Some("0"), None, 0o777);
        assert_eq!(owner.owner.as_deref(), Some("alice"));
        assert_eq!(owner.mode.as_deref(), Some("2755"));
    }

    #[test]
    fn values_become_words_of_the_shell() {
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("it's"), "'it'\\''s'");
        assert_eq!(operand("-x"), "./-x");
        assert_eq!(relative("dir"), "./dir");
        assert_eq!(relative("/dir"), "/dir");
        assert_eq!(parent("/a"), "/");
        assert_eq!(parent("a/b/c"), "a/b");
        assert_eq!(parent("a"), ".");
        assert!(settable("PATH").is_ok());
        assert!(settable("A.B").is_err());
        assert!(settable("UID").is_err());
        assert!(settable("1A").is_err());
    }
}

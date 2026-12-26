//! A machine whose calls are requests `call` to the harness.
//!
//! The harness answers per operation, with the name of the operation and
//! its arguments. So the machine works inside the scope of the try
//! ([`host::Machine::scoped`]), and each call of the machine is one request:
//!
//! | Call | Request |
//! |---|---|
//! | `stat` | `fs.stat` with `path`, inside a scope or not: the checks of `creates` and `removes`, and the two checks of `backup` |
//! | `read` | `fs.bytes` with the arguments of the scope if it is `fs.bytes`; otherwise `fs.read` with `path` |
//! | `list` | `fs.list` with the arguments of the scope |
//! | `open` | `fs.open` with `path`: a stream that another machine reads |
//! | `exec`, `exec_from` | `exec` with the arguments of the scope; a `probe` has the name `exec` |
//! | `resume` | `exec.resume` with the arguments of the scope: a process whose connection was lost and that goes on |
//! | `write`, `write_from` | `file` with the arguments of the scope |
//! | `directory`, `link`, `remove` | The operation of the scope with its arguments: `file`, `directory` or `link` |
//! | `create` | `random.string` with the arguments of the scope |
//! | `existing` | `random.string` with the arguments of the scope and `dryRun: true` |
//! | `network` | The network operation of the scope, with the arguments that reach a machine ([`Answers`](host::Answers)) |
//! | `boot_id`, `reboot` | `bootId` without `args`, and `reboot`, inside a scope or not: the operation `reboot` reads the boot id again on the machine of the session that it opened again |
//!
//! A stream among the arguments is `{$stream: {file: …}}` if its file is on
//! the machine of the call, and otherwise the bytes that the engine read
//! with `fs.open` before the call (conformance/README.md). An answer to
//! `fs.open` can have `content` and a `failure`: the bytes that arrived, and
//! then the failure of the read.
//!
//! Outside a scope only `stat`, `read`, `boot_id` and `reboot` can be asked;
//! every other call fails with `RCL5006`.
//!
//! A call takes the `duration` of its answer on the clock of the case. If
//! the deadline of the try or the cancellation of the run comes first, the
//! call ends there and gives nothing: `exec` gives a process that the
//! machine ended, with empty outputs, and every other call fails with
//! `RCL5003` or `RCL5004` and the outcome `unknown`. A process that ends
//! gives each of its outputs as one piece, if it is not empty.

use std::io::{Cursor, Read};
use std::sync::Arc;

use super::channel::{self, Channel, Request};
use crate::clock::{Waited, Watch};
use crate::diag::Code;
use crate::host::{
    self, CreateRequest, Created, DirectoryRequest, ExecRequest, ExecResult, Exit, Failure, Fate,
    FileInfo, FileKind, Kept, OpScope, Progress, Removal, Source, Stream, WriteRequest, Written,
};
use crate::message::Message;
use crate::op::contract::FILE_INFO_TYPE;
use crate::value::Field;
use crate::value::json::Json;
use crate::value::{self, Type, Value, notation};

/// A machine of the case, by its name: `local`, or a machine that a
/// session reached.
#[derive(Debug)]
pub struct Machine {
    channel: Arc<Channel>,
    name: String,
    pub(super) kernel: Option<String>,
}

/// What the harness answered to a call, before its time passed.
struct Reply {
    result: Option<Vec<(String, Json)>>,
    failure: Option<(Code, String)>,
    duration: i64,
    /// What `exec.resume` found instead of the process.
    state: Option<String>,
}

/// A failure of the protocol: the harness answered something that is not
/// the answer of a machine, or did not answer.
fn protocol(message: impl Into<Message>) -> Failure {
    Failure::new(Code::OPERATION_FAILED, Progress::Unknown, message)
}

impl Machine {
    pub(super) fn new(channel: &Arc<Channel>, name: &str) -> Machine {
        Machine {
            channel: Arc::clone(channel),
            name: name.to_owned(),
            kernel: None,
        }
    }

    /// Closes the session that reached the machine: the request `close`.
    /// Gives the message of a failure.
    pub(super) fn close(&self) -> Result<(), String> {
        let request = Request::new("close").text("machine", &self.name);
        match self.channel.request(request) {
            Some(_) => Ok(()),
            None => Err(format!(
                "the harness did not answer the closing of {}",
                self.name
            )),
        }
    }

    /// Sends the request `call` for `operation` with `args`.
    fn call<'v>(
        &self,
        operation: &str,
        args: impl IntoIterator<Item = (&'v str, &'v Value)>,
    ) -> Result<Reply, Failure> {
        let request = Request::new("call")
            .text("machine", &self.name)
            .text("operation", operation)
            .object("args", args);
        self.reply(operation, request)
    }

    /// Sends the request `call` for `operation` and reads its answer.
    fn reply(&self, operation: &str, request: Request) -> Result<Reply, Failure> {
        let Some(answer) = self.channel.request(request) else {
            return Err(protocol(format!(
                "the harness did not answer the call of {operation} on {}",
                self.name
            )));
        };
        let result = match answer.get("result") {
            None => None,
            Some(Json::Object(members)) => Some(members.clone()),
            Some(_) => return Err(protocol(format!("the result of {operation} is no object"))),
        };
        let failure = match answer.get("failure") {
            None => None,
            Some(doc) => Some(channel::failure(doc).ok_or_else(|| {
                protocol(format!("the failure of {operation} has no code RCLnnnn"))
            })?),
        };
        let duration = match answer.get("duration") {
            None => 0,
            Some(doc) => channel::duration(doc)
                .ok_or_else(|| protocol(format!("the duration of {operation} is no duration")))?,
        };
        let state = match answer.get("state") {
            None => None,
            Some(Json::String(state)) => Some(state.clone()),
            Some(_) => return Err(protocol(format!("the state of {operation} is no string"))),
        };
        Ok(Reply {
            result,
            failure,
            duration,
            state,
        })
    }

    /// The fields of the result of a call that is not `exec`, after its
    /// time: its failure, or the stop that came first.
    fn finish(&self, operation: &str, reply: Reply, watch: &Watch<'_>) -> Result<Fields, Failure> {
        match watch.wait(reply.duration) {
            Waited::Done => {}
            Waited::Deadline => return Err(ended(Code::TIMEOUT, operation)),
            Waited::Canceled => return Err(ended(Code::CANCELED, operation)),
        }
        if let Some((code, message)) = reply.failure {
            return Err(self.failure(operation, code, message));
        }
        match reply.result {
            Some(members) => Ok(Fields {
                operation: operation.to_owned(),
                members,
            }),
            None => Err(protocol(format!(
                "the harness answered {operation} with neither result nor failure"
            ))),
        }
    }

    /// A failure that the harness reports, with the outcome of its code.
    fn failure(&self, operation: &str, code: Code, message: String) -> Failure {
        let message = if message.is_empty() {
            format!("{operation} on {} failed: {}", self.name, code.name())
        } else {
            message
        };
        Failure::new(code, super::progress(code), message)
    }

    fn stat_in(&self, path: &str, watch: &Watch<'_>) -> Result<Option<FileInfo>, Failure> {
        let path_value = Value::str(path);
        let reply = self.call("fs.stat", [("path", &path_value)])?;
        let fields = self.finish("fs.stat", reply, watch)?;
        let ty = Type::Nullable(Box::new(file_info_type()));
        let output = fields.value("output", &ty)?;
        if output.is_null() {
            return Ok(None);
        }
        file_info(&output).map(Some).ok_or_else(|| {
            protocol(format!(
                "the output of fs.stat is no FileInfo: {}",
                notation::write(&output)
            ))
        })
    }

    fn read_file(&self, path: &str, watch: &Watch<'_>) -> Result<Box<dyn Read + Send>, Failure> {
        let path_value = Value::str(path);
        let reply = self.call("fs.read", [("path", &path_value)])?;
        let fields = self.finish("fs.read", reply, watch)?;
        let text = fields.value("output", &Type::String)?;
        let bytes = text.as_str().unwrap_or_default().as_bytes().to_vec();
        Ok(Box::new(Cursor::new(bytes)))
    }

    /// The process of an answer to `exec`, after its time.
    fn process(
        &self,
        reply: Reply,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let stopped = match watch.wait(reply.duration) {
            Waited::Done => None,
            Waited::Deadline => Some(Code::TIMEOUT),
            Waited::Canceled => Some(Code::CANCELED),
        };
        if let Some(code) = stopped {
            // The machine ends the process at the deadline or at the
            // cancellation: it has no exit code and printed nothing.
            return Ok(ExecResult {
                exit: Exit::Signal(9),
                stdout: Vec::new(),
                stderr: Vec::new(),
                stopped: Some(code),
                alone: false,
                fate: Fate::Ended,
            });
        }
        let (failure, members) = match (reply.failure, reply.result) {
            (Some((code, message)), None) => return Err(self.failure("exec", code, message)),
            (failure, Some(members)) => (failure, members),
            (None, None) => {
                return Err(protocol(
                    "the harness answered exec with neither result nor failure",
                ));
            }
        };
        let fields = Fields {
            operation: "exec".to_owned(),
            members,
        };
        let stdout = fields.output("stdout")?;
        let stderr = fields.output("stderr")?;
        let code = fields.value("exitCode", &Type::Nullable(Box::new(Type::Int)))?;
        let (exit, stopped) = match failure {
            None => match code.as_int().and_then(|c| i32::try_from(c).ok()) {
                Some(c) => (Exit::Code(c), None),
                None => return Err(protocol("the result of exec has no exitCode")),
            },
            // A process that a signal ended, with what it printed.
            Some((Code::ENDED_BY_SIGNAL, _)) => (Exit::Signal(9), None),
            // A process that the machine ended, with what arrived.
            Some((code @ (Code::TIMEOUT | Code::CANCELED | Code::CONNECTION_LOST), _)) => {
                (Exit::Unknown, Some(code))
            }
            Some((code, message)) => return Err(self.failure("exec", code, message)),
        };
        for (stream, bytes) in [(Stream::Stdout, &stdout), (Stream::Stderr, &stderr)] {
            if !bytes.is_empty() {
                output(stream, bytes);
            }
        }
        Ok(ExecResult {
            exit,
            stdout,
            stderr,
            stopped,
            alone: false,
            fate: Fate::Ended,
        })
    }
}

/// The failure of a call that a stop ended before its time passed.
fn ended(code: Code, operation: &str) -> Failure {
    let why = if code == Code::CANCELED {
        "the run was canceled"
    } else {
        "the deadline passed"
    };
    Failure::new(
        code,
        Progress::Unknown,
        format!("{operation} was ended: {why} before it was over"),
    )
}

/// The result fields of an answer.
struct Fields {
    operation: String,
    members: Vec<(String, Json)>,
}

impl Fields {
    /// The field `name` as a value of the type `ty`. A field that is not
    /// there is Missing.
    fn value(&self, name: &str, ty: &Type) -> Result<Value, Failure> {
        match channel::member(&self.members, name) {
            None => Ok(Value::MISSING),
            Some(doc) => notation::from_json(doc, ty).map_err(|e| {
                protocol(format!(
                    "the field {name} of the result of {}: {e}",
                    self.operation
                ))
            }),
        }
    }

    /// `changed`.
    fn changed(&self) -> Result<bool, Failure> {
        self.value("changed", &Type::Bool)?
            .as_bool()
            .ok_or_else(|| protocol(format!("the result of {} has no changed", self.operation)))
    }

    /// An output of a process: a string, or bytes.
    fn output(&self, name: &str) -> Result<Vec<u8>, Failure> {
        let value = self.value(name, &Type::Any)?;
        Ok(match (value.as_str(), value.as_bytes()) {
            (Some(text), _) => text.as_bytes().to_vec(),
            (None, Some(bytes)) => bytes.to_vec(),
            (None, None) => Vec::new(),
        })
    }
}

/// The content of a file of `random.string` that keeps `value`: the value
/// and a line feed (operations.md, section 5.2).
fn file_of(value: &str) -> Vec<u8> {
    let mut content = value.as_bytes().to_vec();
    content.push(b'\n');
    content
}

/// The type `FileInfo` of the contract, for the reader of the notation.
fn file_info_type() -> Type {
    let fields = FILE_INFO_TYPE
        .fields()
        .iter()
        .map(|name| {
            Field::from(match name.as_str() {
                "size" | "permissions" => Type::Int,
                "modified" => Type::Datetime,
                _ => Type::String,
            })
        })
        .collect();
    Type::Record(&FILE_INFO_TYPE, fields)
}

/// A [`FileInfo`] from a value of the type `FileInfo`. A field that the
/// harness leaves out is empty or zero.
fn file_info(value: &Value) -> Option<FileInfo> {
    let record = value.as_record()?;
    let text = |name: &str| {
        record
            .field(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let int = |name: &str| record.field(name).and_then(Value::as_int).unwrap_or(0);
    let kind = match text("kind").as_str() {
        "file" => FileKind::File,
        "directory" => FileKind::Directory,
        "link" => FileKind::Link,
        _ => FileKind::Other,
    };
    Some(FileInfo {
        name: text("name"),
        path: text("path"),
        kind,
        size: u64::try_from(int("size")).unwrap_or(0),
        modified: record
            .field("modified")
            .and_then(Value::as_datetime)
            .map_or(0, |(secs, _)| secs),
        mode: u32::try_from(int("permissions")).unwrap_or(0),
    })
}

impl host::Machine for Machine {
    fn name(&self) -> &str {
        &self.name
    }

    fn kernel(&self) -> Option<&str> {
        self.kernel.as_deref()
    }

    fn scoped<'a>(&'a self, op: OpScope<'a>) -> Option<Box<dyn host::Machine + 'a>> {
        Some(Box::new(Scoped { machine: self, op }))
    }

    fn exec(
        &self,
        request: &ExecRequest,
        _: &Watch<'_>,
        _: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        Err(Failure::new(
            Code::OPERATION_FAILED,
            Progress::NotStarted,
            format!(
                "the scripted machine {} runs {:?} only for an operation",
                self.name, request.cmd
            ),
        ))
    }

    fn stat(&self, path: &str, watch: &Watch<'_>) -> Result<Option<FileInfo>, Failure> {
        self.stat_in(path, watch)
    }

    fn read<'w>(
        &self,
        path: &str,
        watch: &Watch<'w>,
    ) -> Result<Box<dyn Read + Send + 'w>, Failure> {
        self.read_file(path, watch)
    }

    fn boot_id(&self, watch: &Watch<'_>) -> Result<String, Failure> {
        let request = Request::new("call")
            .text("machine", &self.name)
            .text("operation", "bootId");
        let reply = self.reply("bootId", request)?;
        let fields = self.finish("bootId", reply, watch)?;
        match fields.value("output", &Type::String)?.as_str() {
            Some(id) => Ok(id.to_owned()),
            None => Err(protocol("the result of bootId has no output")),
        }
    }

    /// The entry of `world` for `reboot` has no result (sessions.md,
    /// section 9).
    fn reboot(&self, watch: &Watch<'_>) -> Result<(), Failure> {
        let mut reply = self.call("reboot", [])?;
        reply.result.get_or_insert_default();
        self.finish("reboot", reply, watch).map(|_| ())
    }
}

/// The machine inside the try of one operation.
struct Scoped<'a> {
    machine: &'a Machine,
    op: OpScope<'a>,
}

/// A source as an argument of a call: `{$stream: {file: …}}` for a file of
/// the machine of the call, which is known, so the marker names no session,
/// and otherwise the bytes. If the source fails, the operation has the
/// outcome `progress`.
pub(crate) fn stream_argument(source: Source<'_>, progress: Progress) -> Result<Value, Failure> {
    let mut reader = match source {
        Source::File(path) => {
            return Ok(Value::stream(value::Stream::new(&path, "", Arc::new(()))));
        }
        Source::Reader(reader) => reader,
    };
    let mut bytes = Vec::new();
    match reader.read_to_end(&mut bytes) {
        Ok(_) => Ok(Value::bytes(bytes)),
        Err(e) => Err(Failure {
            progress,
            ..Failure::from_io(e).unwrap_or_else(|e| protocol(e.to_string()))
        }),
    }
}

/// The result of a process that the machine keeps as `kept`: what arrived
/// before stands in front of what `result` brought, and a lost connection is
/// not the end.
fn keep(result: Result<ExecResult, Failure>, mut kept: Kept) -> Result<ExecResult, Failure> {
    let mut result = match result {
        Err(failure) if failure.code == Code::CONNECTION_LOST => {
            ExecResult::lost(Kept::default(), failure.code, Fate::Ended)
        }
        result => result?,
    };
    kept.stdout.append(&mut result.stdout);
    kept.stderr.append(&mut result.stderr);
    if result.stopped == Some(Code::CONNECTION_LOST) {
        result.fate = Fate::Kept(Box::new(kept));
    } else {
        result.stdout = kept.stdout;
        result.stderr = kept.stderr;
    }
    Ok(result)
}

impl Scoped<'_> {
    /// The arguments of the operation by name.
    fn args(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.op.names.iter().copied().zip(self.op.values)
    }

    /// The call of the operation `name`, whose argument `arg` is a stream.
    /// `progress` is the outcome of the operation if the source fails.
    fn call_from(
        &self,
        name: &str,
        arg: &str,
        source: Source<'_>,
        progress: Progress,
    ) -> Result<Reply, Failure> {
        let value = stream_argument(source, progress)?;
        let args = self
            .args()
            .map(|(name, given)| (name, if name == arg { &value } else { given }));
        self.machine.call(name, args)
    }

    /// The result of `file`.
    fn written(&self, reply: Reply, watch: &Watch<'_>) -> Result<Written, Failure> {
        let fields = self.machine.finish("file", reply, watch)?;
        Ok(Written {
            changed: fields.changed()?,
            warnings: Vec::new(),
        })
    }

    /// The call of the operation of the scope, under `name`.
    fn fields(&self, name: &str, watch: &Watch<'_>) -> Result<Fields, Failure> {
        let reply = self.machine.call(name, self.args())?;
        self.machine.finish(name, reply, watch)
    }
}

/// The end of a stream: the failure of its read, or nothing.
struct Cut(Option<Failure>);

impl Read for Cut {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        self.0.take().map_or(Ok(0), |failure| Err(failure.into()))
    }
}

impl host::Answers for Scoped<'_> {
    fn answer(
        &self,
        args: &[(&str, Value)],
        wanted: &[(&str, Type)],
        watch: &Watch<'_>,
    ) -> Result<Vec<Value>, Failure> {
        let name = self.op.name;
        let args = args.iter().map(|(name, value)| (*name, value));
        let reply = self.machine.call(name, args)?;
        let fields = self.machine.finish(name, reply, watch)?;
        wanted
            .iter()
            .map(|(name, ty)| fields.value(name, ty))
            .collect()
    }
}

impl host::Machine for Scoped<'_> {
    fn name(&self) -> &str {
        &self.machine.name
    }

    fn network(&self) -> Result<host::Route<'_>, Failure> {
        Ok(host::Route::Answered(self))
    }

    fn exec(
        &self,
        request: &ExecRequest,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let reply = self.machine.call("exec", self.args())?;
        let result = self.machine.process(reply, watch, output);
        if request.keep.is_none() {
            return result;
        }
        let kept = Kept {
            name: request.program(),
            ..Kept::default()
        };
        keep(result, kept)
    }

    /// The answer has `state` for a process that the machine does not have:
    /// `absent`, `gone` or `short` (conformance/README.md). A process that
    /// takes no time any more has ended.
    fn resume(
        &self,
        mut kept: Kept,
        watch: &Watch<'_>,
        late: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let reply = self.machine.call("exec.resume", self.args())?;
        // The harness always answers.
        kept.until = None;
        let fate = match reply.state.as_deref() {
            None => None,
            Some("absent") => return Err(kept.not_started()),
            Some("gone") => Some(Fate::Gone),
            Some("short") => Some(Fate::Short),
            Some(other) => {
                return Err(protocol(format!(
                    "the harness answered exec.resume with the state {other:?}"
                )));
            }
        };
        if let Some(fate) = fate {
            return Ok(ExecResult::lost(kept, Code::CONNECTION_LOST, fate));
        }
        let watch = if reply.duration == 0 { late } else { watch };
        keep(self.machine.process(reply, watch, output), kept)
    }

    fn exec_from(
        &self,
        _: &ExecRequest,
        input: Source<'static>,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let reply = self.call_from("exec", "stdin", input, Progress::Unknown)?;
        self.machine.process(reply, watch, output)
    }

    fn stat(&self, path: &str, watch: &Watch<'_>) -> Result<Option<FileInfo>, Failure> {
        self.machine.stat_in(path, watch)
    }

    fn boot_id(&self, watch: &Watch<'_>) -> Result<String, Failure> {
        self.machine.boot_id(watch)
    }

    fn reboot(&self, watch: &Watch<'_>) -> Result<(), Failure> {
        self.machine.reboot(watch)
    }

    fn list(&self, _: &str, watch: &Watch<'_>) -> Result<Vec<FileInfo>, Failure> {
        let fields = self.fields("fs.list", watch)?;
        let ty = Type::List(Box::new(file_info_type()));
        let output = fields.value("output", &ty)?;
        output
            .as_list()
            .unwrap_or_default()
            .iter()
            .map(|entry| {
                file_info(entry).ok_or_else(|| protocol("an entry of fs.list is no FileInfo"))
            })
            .collect()
    }

    fn read<'w>(
        &self,
        path: &str,
        watch: &Watch<'w>,
    ) -> Result<Box<dyn Read + Send + 'w>, Failure> {
        if self.op.name != "fs.bytes" {
            return self.machine.read_file(path, watch);
        }
        let fields = self.fields("fs.bytes", watch)?;
        let bytes = fields.value("output", &Type::Bytes)?;
        Ok(Box::new(Cursor::new(
            bytes.as_bytes().unwrap_or_default().to_vec(),
        )))
    }

    fn open(&self, path: &str, watch: &Watch<'_>) -> Result<(u64, Box<dyn Read + Send>), Failure> {
        let mut reply = self
            .machine
            .call("fs.open", [("path", &Value::str(path))])?;
        let begun = reply.result.is_some();
        // A read that failed after it began gives what arrived first.
        let failure = reply.failure.take_if(|_| begun);
        let fields = self.machine.finish("fs.open", reply, watch)?;
        let bytes = fields.output("content")?;
        let size = bytes.len() as u64;
        let failure = failure.map(|(code, message)| self.machine.failure("fs.open", code, message));
        Ok((size, Box::new(Cursor::new(bytes).chain(Cut(failure)))))
    }

    fn write(&self, _: &WriteRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        self.written(self.machine.call("file", self.args())?, watch)
    }

    fn write_from(
        &self,
        _: &WriteRequest,
        content: Source<'_>,
        watch: &Watch<'_>,
    ) -> Result<Written, Failure> {
        let reply = self.call_from("file", "content", content, Progress::Completed)?;
        self.written(reply, watch)
    }

    fn directory(&self, _: &DirectoryRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        Ok(self.fields(self.op.name, watch)?.changed()?.into())
    }

    fn remove(&self, _: &str, _: Removal, watch: &Watch<'_>) -> Result<bool, Failure> {
        self.fields(self.op.name, watch)?.changed()
    }

    fn link(&self, _: &str, _: &str, watch: &Watch<'_>) -> Result<Written, Failure> {
        Ok(self.fields(self.op.name, watch)?.changed()?.into())
    }

    fn create(&self, _: &CreateRequest, watch: &Watch<'_>) -> Result<Created, Failure> {
        let fields = self.fields("random.string", watch)?;
        let output = fields.value("output", &Type::String)?;
        let Some(value) = output.as_str() else {
            return Err(protocol("the result of random.string has no output"));
        };
        let content = file_of(value);
        if fields.changed()? {
            Ok(Created::New {
                content,
                warnings: Vec::new(),
            })
        } else {
            Ok(Created::Exists(content))
        }
    }

    fn existing(&self, _: &str, watch: &Watch<'_>) -> Result<Option<Vec<u8>>, Failure> {
        let yes = Value::TRUE;
        let args = self.args().chain([("dryRun", &yes)]);
        let reply = self.machine.call("random.string", args)?;
        let fields = self.machine.finish("random.string", reply, watch)?;
        // A path where nothing is has only `changed: true`.
        if fields.changed()? {
            return Ok(None);
        }
        let output = fields.value("output", &Type::String)?;
        match output.as_str() {
            Some(value) => Ok(Some(file_of(value))),
            None => Err(protocol("the result of random.string has no output")),
        }
    }
}

//! The interface of an operation, and the result record that the engine
//! builds around what an operation does (operations.md, section 1).

use std::borrow::Cow;
use std::time::Duration;

use super::stream::Streams;
use super::{Arg, Level, Part};
use crate::clock::{Clock, Watch};
use crate::diag::Code;
use crate::event::{Managed, report};
use crate::host::{ExecResult, Kept, Machine, Stream};
pub use crate::host::{Failure, Progress};
use crate::message::{Message, Quote, Shown};
use crate::terminal::Terminal;
use crate::value::{RecordType, Value};

/// The facts about an operation that the engine needs. Each operation has
/// one constant of this type next to its code. The contract file of the
/// operation is the source of these facts: the build script generates the
/// constants of the contracts `core` and `net` into [`crate::op::contract`]. The
/// engine has no list of names.
#[derive(Debug)]
pub struct OpInfo {
    /// The name of the contract of the operation, such as `core`.
    pub contract: &'static str,
    /// The name of the operation in its contract, such as `exec`.
    pub name: &'static str,
    /// The names of the arguments, in the order of the contract.
    pub args: &'static [&'static str],
    /// The sensitive mark of each argument, in the same order: the sinks
    /// that keep a sensitive value protected (contracts/README.md).
    pub sensitive: &'static [Sensitive],
    /// Whether the operation belongs to the interface `host`, so that its
    /// events name a machine.
    pub host: bool,
    /// The machine of the program, for an operation of the interface
    /// `host`. The facts of an operation are in a program only if the
    /// program uses the operation, so a program links the machine only if
    /// one of its operations can work on it.
    pub machine: Option<&'static dyn Machine>,
    /// The type of every result of the operation: the common fields, then
    /// `output`, then the result fields of the contract. A step without an
    /// output has Missing in `output`.
    pub result: &'static RecordType,
    /// The default deadline of the contract in nanoseconds, the key
    /// `timeout`: [`DEFAULT_TIMEOUT`] when the contract names none, and
    /// `None` for `timeout: none` (execution.md, section 3.5).
    pub timeout: Option<i64>,
    /// The value of `changed` after a success, before policies.
    pub changed: Changed,
    /// The capability `planning`: how a dry run treats the operation
    /// (operations.md, section 2.1).
    pub planning: Planning,
    /// The capability `application`: with planning, a dry run compares
    /// and leaves the change out.
    pub application: bool,
    /// The capability `reconciliation`: another try is safe after an
    /// unknown outcome (operations.md, section 2.1).
    pub reconciliation: bool,
    /// The capability `cancellation`: work that runs can be stopped.
    pub cancellation: bool,
    /// The capability `diff`: the operation can describe its change.
    pub diff: bool,
    /// The operation of which this one is a form, the contract key
    /// `formOf`: `exec` for `probe`. Events name that operation, as the
    /// calls of a conformance case do (conformance/README.md).
    pub form_of: Option<&'static str>,
    /// The thing that the operation manages, the contract key `manages`.
    pub manages: Option<Manages>,
}

/// What an operation manages, the key `manages` of its contract or of the
/// manifest of its package (contracts/README.md, section "The thing that an
/// operation manages").
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Manages {
    /// The kind of the thing, such as `file` or `std/cron/job`.
    pub kind: Cow<'static, str>,
    /// The arguments that name the thing, as indexes into the arguments of
    /// the operation or into the parameters of the module.
    pub key: Cow<'static, [usize]>,
    /// Whether other steps can manage the rest of the thing.
    pub part: bool,
}

impl Manages {
    /// The things of one invocation, whose event shows `shown(i)` for the
    /// argument with the index `i`, and nothing for one without a value.
    pub(super) fn things(&self, shown: impl Fn(usize) -> Option<Value>) -> Vec<Managed<'_>> {
        let key: Vec<Value> = self
            .key
            .iter()
            .map(|&i| shown(i).filter(|v| !v.is_missing()).unwrap_or(Value::NULL))
            .collect();
        let thing = |key: Vec<Value>| {
            // An empty key names a thing that a machine has once.
            let named = key.is_empty() || key.iter().any(|v| !v.is_null());
            named.then_some(Managed {
                kind: &self.kind,
                key,
                part: self.part,
            })
        };
        // At most one argument is a list.
        let list = key
            .iter()
            .enumerate()
            .find_map(|(at, v)| Some((at, v.as_list()?)));
        let Some((at, list)) = list else {
            return thing(key).into_iter().collect();
        };
        let one = |item: &Value| {
            let mut key = key.clone();
            key[at] = item.clone();
            thing(key)
        };
        list.iter().filter_map(one).collect()
    }
}

/// How an argument treats a sensitive value, the key `sensitive` of a
/// contract.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sensitive {
    /// It accepts none: `reject`, or no key.
    Reject,
    /// It keeps the value protected: `accept`.
    Accept,
    /// It passes the value on where it can be seen: `expose`.
    Expose,
}

/// The contract key `changed`: the value of `changed` after a success.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Changed {
    /// No success changes the machine.
    False,
    /// Every success changes the machine.
    True,
    /// The operation cannot tell: null.
    Null,
    /// The operation determines it for each invocation.
    Computed,
}

/// The capability `planning`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Planning {
    /// A dry run leaves the operation out.
    No,
    /// A dry run performs the operation, or compares with `application`.
    Yes,
    /// A dry run performs the operation if its argument `readOnly` is true.
    Conditional,
}

/// The default deadline of an operation whose contract names none: 10
/// minutes.
pub const DEFAULT_TIMEOUT: i64 = 10 * 60 * 1_000_000_000;

impl OpInfo {
    /// The name of the operation as a plan has it: the contract and the
    /// operation, such as `core/exec`.
    pub fn plan_name(&self) -> String {
        format!("{}/{}", self.contract, self.name)
    }

    /// The name of the operation in events: the operation of which it is a
    /// form, or its own name.
    pub fn event_name(&self) -> &'static str {
        self.form_of.unwrap_or(self.name)
    }

    /// The index of the argument `name` in the order of the contract.
    pub fn arg_index(&self, name: &str) -> Option<usize> {
        self.args.iter().position(|a| *a == name)
    }

    /// The number of result fields that the contract declares.
    pub fn result_fields(&self) -> usize {
        self.result.len() - COMMON_FIELDS - 1
    }
}

/// The number of common fields of a result, from `status` to `error`.
pub const COMMON_FIELDS: usize = 9;

/// Declares the result type of an operation: the common fields of
/// operations.md, section 1.1, then `output`, then the result fields of the
/// contract. Every result of the operation has this layout, whether its
/// step has an output or not (design/architecture.md, section 5.7).
///
/// ```
/// rcl_rt::result_type!(EXAMPLE, "example", ["value"]);
/// assert_eq!(EXAMPLE.len(), 11);
/// assert_eq!(EXAMPLE.index("output"), Some(9));
/// assert_eq!(EXAMPLE.index("value"), Some(10));
/// ```
#[macro_export]
macro_rules! result_type {
    ($ty:ident, $name:literal, [$($field:literal),* $(,)?]) => {
        /// The result type of the operation.
        pub static $ty: $crate::value::RecordType = $crate::value::RecordType::new(
            $name,
            &[
                $crate::value::StrRef::new("status"),
                $crate::value::StrRef::new("outcome"),
                $crate::value::StrRef::new("succeeded"),
                $crate::value::StrRef::new("failed"),
                $crate::value::StrRef::new("skipped"),
                $crate::value::StrRef::new("changed"),
                $crate::value::StrRef::new("attempts"),
                $crate::value::StrRef::new("duration"),
                $crate::value::StrRef::new("error"),
                $crate::value::StrRef::new("output"),
                $($crate::value::StrRef::new($field),)*
            ],
        );
    };
}

/// The record type `Error` of operations.md, section 1.2.
pub use crate::op::contract::ERROR_TYPE;

/// Makes a value of the type `Error`.
pub fn error_value(code: Code, message: &Shown) -> Value {
    Value::record(
        &ERROR_TYPE,
        vec![
            Value::string(code.to_string()),
            Value::from_static(code.name()),
            Value::str(message),
        ],
    )
}

/// What one try of an operation gives.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Outcome {
    /// The failure, or `None` for a success.
    pub failure: Option<Failure>,
    /// The value of `changed`; `None` is null.
    pub changed: Option<bool>,
    /// The result fields of the contract, in its order, without `output`.
    /// An absent field is Missing. An empty vector means that every field
    /// is absent.
    pub fields: Vec<Value>,
    /// The output of the contract, the result field `output`, or Missing
    /// for an operation without one.
    pub output: Value,
    /// Problems that do not change the result, such as a directory that
    /// was not flushed after a write. The run reports each one as a
    /// warning with the position of the step.
    pub warnings: Vec<Message>,
}

impl Outcome {
    /// A success that changed what `changed` says, with the result fields.
    pub fn success(changed: Option<bool>, fields: Vec<Value>) -> Outcome {
        Outcome {
            failure: None,
            changed,
            fields,
            output: Value::MISSING,
            warnings: Vec::new(),
        }
    }

    /// A success that changed nothing, with the output of the contract.
    pub fn output(output: Value) -> Outcome {
        Outcome {
            output,
            ..Outcome::success(Some(false), Vec::new())
        }
    }

    /// A failure without result fields.
    pub fn failure(failure: Failure, changed: Option<bool>) -> Outcome {
        Outcome {
            failure: Some(failure),
            changed,
            fields: Vec::new(),
            output: Value::MISSING,
            warnings: Vec::new(),
        }
    }
}

/// The bound arguments of an invocation, by the index of the contract. An
/// argument that the invocation does not give is Missing; the operation
/// applies the default of its contract.
#[derive(Clone, Debug, Default)]
pub struct Args {
    values: Vec<Value>,
    /// For an argument whose value is not public, its parts that are not:
    /// none of them for the whole value, as in [`Arg::parts`](super::Arg).
    hidden: Vec<Option<Vec<Part>>>,
    /// No message quotes an argument, whatever its level: the step or a
    /// module around it has `sensitive: true` (secrets.md, section 7.1).
    private: bool,
}

impl Args {
    /// Arguments for an operation with `count` arguments, all Missing.
    pub fn new(count: usize) -> Args {
        Args {
            values: vec![Value::MISSING; count],
            hidden: vec![None; count],
            private: false,
        }
    }

    /// The same arguments, which no message quotes if `private`.
    #[must_use]
    pub fn private(mut self, private: bool) -> Args {
        self.private = private;
        self
    }

    /// Binds `value` to the argument `arg` of an invocation, with its level.
    pub fn bind(&mut self, arg: &Arg, value: Value) {
        self.values[arg.index] = value;
        self.hidden[arg.index] = (!arg.expr.level.is_public()).then(|| arg.parts.clone());
    }

    /// Takes the argument at `from` of `args`, with its level, as the
    /// argument at `index`: for an operation that is performed as another
    /// one.
    pub fn take(&mut self, index: usize, args: &Args, from: usize) {
        self.values[index] = args.values[from].clone();
        self.hidden[index] = args.hidden[from].clone();
        self.private |= args.private;
    }

    /// Whether the value of the argument at `index` is public. A
    /// `file` whose content is not public gets the mode `0o600`
    /// (operations.md, section 4.2).
    pub fn public(&self, index: usize) -> bool {
        self.hidden[index].is_none()
    }

    /// Whether a message can quote the argument at `index`.
    pub fn shows(&self, index: usize) -> bool {
        !self.private && self.public(index)
    }

    /// Whether the value at `key` of the map in the argument at `index` is
    /// public. A map that was written in place is judged part by part, and
    /// every other one as a whole (secrets.md, section 7).
    pub fn public_key(&self, index: usize, key: &str) -> bool {
        match &self.hidden[index] {
            None => true,
            Some(parts) => {
                let hides = |part: &Part| matches!(part, Part::Key(k) if k == key);
                !parts.is_empty() && !parts.iter().any(hides)
            }
        }
    }

    /// The level of the arguments together: public if each of them is.
    pub(crate) fn level(&self) -> Level {
        if !self.private && self.hidden.iter().all(Option::is_none) {
            Level::Public
        } else {
            Level::Sensitive
        }
    }

    /// The element `item` of the list in the argument at `index`, for a
    /// message. A list that was written in place is judged element by
    /// element, and every other one as a whole. A private step hides
    /// even the program name (secrets.md, section 7.1).
    pub fn quote_item(&self, index: usize, item: usize) -> Quote {
        let public = match &self.hidden[index] {
            None => true,
            Some(parts) => !parts.is_empty() && !parts.contains(&Part::Index(item)),
        };
        let text = self.values[index].as_list().and_then(|l| l.get(item));
        Quote::new(
            text.and_then(Value::as_str).unwrap_or_default(),
            public && !self.private,
        )
    }

    /// The name `key` of the map in the argument at `index`, for a message.
    /// The names of a map that was written in place are public (secrets.md,
    /// section 4), and those of every other map have the level of the map.
    pub fn quote_name(&self, index: usize, key: &str) -> Quote {
        let public = match &self.hidden[index] {
            None => true,
            Some(parts) => !parts.is_empty(),
        };
        let public = public && !self.private;
        Quote::new(format_args!("{key:?}"), public)
    }

    /// The argument at `index`.
    pub fn get(&self, index: usize) -> &Value {
        &self.values[index]
    }

    /// Sets the argument at `index` to a value that no scenario gives, and
    /// leaves its level.
    pub fn set(&mut self, index: usize, value: Value) {
        self.values[index] = value;
    }

    /// All arguments, in the order of the contract.
    pub fn values(&self) -> &[Value] {
        &self.values
    }
}

/// An argument that is outside the limits of its contract.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ArgError {
    /// The index of the argument in the order of the contract.
    pub index: usize,
    /// A text for people.
    pub message: Message,
}

impl ArgError {
    /// The error of the argument at `index`. A message that is a `String`
    /// is redacted if the invocation gives a value that is not public.
    pub fn new(index: usize, message: impl Into<Message>) -> ArgError {
        ArgError {
            index,
            message: message.into(),
        }
    }
}

/// What an operation gets from the engine for one try.
pub struct OpCx<'a> {
    /// The clock of the run.
    pub clock: &'a dyn Clock,
    /// The machine that the operation works on: the target of the step.
    pub machine: &'a dyn Machine,
    /// The deadline of the execution, as a value of [`Clock::elapsed`], or
    /// `None`. A try that is still running then is ended.
    pub deadline: Option<i64>,
    /// Takes the pieces of the outputs of a process while it runs.
    pub output: &'a mut dyn FnMut(Stream, &[u8]),
    /// Whether the run is a dry run. The mode decided to perform the
    /// operation; an operation such as `sleep` then does its work without
    /// waiting (operations.md, section 5).
    pub dry_run: bool,
    /// The terminal that prompts ask on (operations.md, section 5.1).
    pub terminal: &'a dyn Terminal,
    /// Makes and opens streams (network.md, section 10).
    pub streams: &'a dyn Streams,
    /// Whether the step marks a field of its result as sensitive. A message
    /// then quotes nothing of the result (secrets.md, section 3).
    pub sensitive: bool,
    /// The session of the try, or `None` on the machine of the program.
    pub session: Option<&'a dyn SystemSession>,
    /// The variables of the environment of the program that no process of the
    /// scenario gets.
    pub without: &'static [&'static str],
}

impl<'a> OpCx<'a> {
    /// What a blocking call of the try watches.
    pub fn watch(&self) -> Watch<'a> {
        Watch {
            clock: self.clock,
            deadline: self.deadline,
        }
    }
}

/// The session of a try: for `reboot`, the operation that works on a session
/// and not only on its machine, and for a process that outlives its
/// connection (design/runtime.md, section 13.18).
pub trait SystemSession {
    /// How long the session waits for its machine after a loss, or `None`
    /// if it does not wait. Such a session keeps no process.
    fn patience(&self) -> Option<Duration>;

    /// Waits for the machine of `kept`, whose connection was lost during the
    /// try, opens the session again and picks the process up
    /// ([`Machine::resume`]). `deadline` is the one of the try. If the
    /// machine does not come back, the result has the fate
    /// [`Away`](crate::host::Fate::Away).
    fn resume(
        &self,
        kept: Kept,
        deadline: Option<i64>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure>;

    /// The try started a process that its machine kept, and nobody saw its
    /// end. It can still run or have done its work, so a loss of the
    /// connection is no reason to start it again.
    fn unseen(&self);

    /// Reads the boot id of the system through the connection that the
    /// session has now. A connection that is lost during the call is lost
    /// for the session too.
    fn boot_id(&self) -> Result<String, Failure>;

    /// Starts the restart of the system. The connection is lost then, with
    /// those of the sessions on the same system: the session below a `sudo`,
    /// and every session that works through one of them. The loss of the
    /// connection during the call is no failure.
    fn restart(&self) -> Result<(), Failure>;

    /// Whether the session is open now.
    fn is_open(&self) -> bool;

    /// Makes one try to open the session, with the sessions that it works
    /// through.
    fn open(&self) -> Result<(), Failure>;

    /// Opens the sessions again that worked through the connection of the
    /// session when the restart began.
    fn reopen(&self) -> Result<(), Failure>;
}

/// An operation: the primitive work of a step.
pub trait Operation: Send + Sync {
    /// The facts about the operation.
    fn info(&self) -> &'static OpInfo;

    /// Checks the bound arguments against the limits of the contract before
    /// the operation starts. An error becomes `RCL4005` at the value of the
    /// argument, and the operation does not start. In a dry run an
    /// argument can be unknown: the engine takes an error at such an
    /// argument for none, and checks again without it (dry-run.md, section
    /// 3.3).
    fn check(&self, args: &Args) -> Result<(), ArgError> {
        let _ = args;
        Ok(())
    }

    /// Checks the target before each try. Returning true before the first
    /// try skips the operation without publishing a start event; before a
    /// later try it ends the tries, and the failure of the last one stands.
    /// A failure of the check starts no try and ends the execution. The
    /// calls of the check observe `watch`, the limits of the tries.
    fn should_skip(
        &self,
        _machine: &dyn Machine,
        _args: &Args,
        _watch: &Watch<'_>,
    ) -> Result<bool, Failure> {
        Ok(false)
    }

    /// Whether [`Operation::should_skip`] calls the machine for these
    /// arguments. The events of an operation that a dry run leaves out
    /// name the machine only then (dry-run.md, section 9.1).
    fn checks_machine(&self, _args: &Args) -> bool {
        false
    }

    /// Whether a try needs its session ready: an operation of the interface
    /// `host` does (sessions.md, section 1.3). The engine makes the session
    /// ready before each try and gives the operation its machine. An
    /// operation that needs no session works on the machine of the program.
    /// One of the interface `host` that touches no machine, `fs.stream`,
    /// has the session of its step without opening it.
    fn needs_session(&self) -> bool {
        self.info().host
    }

    /// Whether the operation refuses the machine of the program: a session
    /// of the type `local`, and one that works through it. The engine then
    /// opens nothing for a try there, and the try has no session.
    fn refuses_program(&self) -> bool {
        false
    }

    /// Whether the invocation only reads, so that its `changed` is always
    /// false, whatever `changedWhen` says (execution.md, section 3.3).
    fn read_only(&self, _args: &Args) -> bool {
        false
    }

    /// Whether another try is safe after a try whose outcome is unknown
    /// (execution.md, section 3.2). By default the capability
    /// `reconciliation` decides.
    fn safe_to_repeat(&self, _args: &Args) -> bool {
        self.info().reconciliation
    }

    /// Performs one try.
    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome;

    /// Compares the machine with what the operation would make it, for a
    /// dry run of an operation with the capabilities `planning` and
    /// `application` (dry-run.md). Reads and changes nothing else. Gives
    /// the outcome that a run would have, with `changed` null where the
    /// calls cannot tell, and the difference of the content if it can be
    /// shown. An operation without the capability `application` is never
    /// compared; by default the change is unknown.
    fn compare(&self, cx: &mut OpCx<'_>, args: &Args) -> (Outcome, Option<Diff>) {
        let _ = (cx, args);
        (Outcome::success(None, Vec::new()), None)
    }
}

/// The difference of the content of a file in a dry run (operations.md,
/// section 4.5). An event shows it if both contents are text; the report
/// for a person names the size and the digest of any other content.
#[derive(Clone, Debug)]
pub struct Diff {
    /// The path of the file.
    pub path: String,
    /// The content of the file, or `None` if a run creates the file.
    pub before: Option<Vec<u8>>,
    /// The new content.
    pub after: Vec<u8>,
    /// Writes the difference for the report of a dry run. Every program has
    /// the report, and only one with `file` makes a difference: through this
    /// pointer it alone links the unified format and SHA-256.
    write: fn(&mut String, &Diff),
}

impl PartialEq for Diff {
    fn eq(&self, other: &Diff) -> bool {
        // Every difference has the same `write`, and the address of a
        // function says nothing about it.
        (&self.path, &self.before, &self.after) == (&other.path, &other.before, &other.after)
    }
}

impl Eq for Diff {}

impl Diff {
    /// The difference of the file `path`, whose content becomes `after`.
    pub fn new(path: String, before: Option<Vec<u8>>, after: Vec<u8>) -> Diff {
        Diff {
            path,
            before,
            after,
            write: report::diff,
        }
    }

    /// Writes the difference as the report of a dry run shows it, each line
    /// indented under its step.
    pub(crate) fn write(&self, out: &mut String) {
        (self.write)(out, self);
    }

    /// The old and the new content as text: the field `diff` of the event
    /// `finished`. `None` if one of them is not valid UTF-8.
    pub fn texts(&self) -> Option<(Option<&str>, &str)> {
        let before = match &self.before {
            Some(before) => Some(std::str::from_utf8(before).ok()?),
            None => None,
        };
        Some((before, std::str::from_utf8(&self.after).ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_names_many_things_and_null_alone_names_none() {
        let s = Value::str;
        let list = |items: &[&str]| Value::list(items.iter().map(|i| Value::str(i)).collect());
        // The values of the arguments, and the key of each thing.
        for (args, want) in [
            (vec![s("root"), s("a")], vec![vec![s("root"), s("a")]]),
            (
                vec![Value::MISSING, s("a")],
                vec![vec![Value::NULL, s("a")]],
            ),
            (vec![Value::NULL, Value::NULL], vec![]),
            (
                vec![s("root"), list(&["a", "b"])],
                vec![vec![s("root"), s("a")], vec![s("root"), s("b")]],
            ),
            (vec![s("root"), list(&[])], vec![]),
            // The event does not show the elements of the list.
            (
                vec![Value::NULL, Value::NOT_KEPT],
                vec![vec![Value::NULL, Value::NOT_KEPT]],
            ),
            (vec![], vec![vec![]]),
        ] {
            let manages = Manages {
                kind: "job".into(),
                key: (0..args.len()).collect::<Vec<_>>().into(),
                part: true,
            };
            let things = manages.things(|i| Some(args[i].clone()));
            assert!(things.iter().all(|t| t.kind == "job" && t.part));
            let keys: Vec<Vec<Value>> = things.into_iter().map(|t| t.key).collect();
            assert_eq!(keys, want, "{args:?}");
        }
    }
}

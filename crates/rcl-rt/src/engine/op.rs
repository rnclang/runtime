//! The interface of an operation, and the result record that the engine
//! builds around what an operation does (operations.md, section 1).

use crate::clock::{Clock, Watch};
use crate::diag::Code;
pub use crate::host::{Failure, Progress};
use crate::host::{Machine, Stream};
use crate::value::{RecordType, StrRef, Value};

/// The facts about an operation that the engine needs. Each operation has
/// one constant of this type next to its code. The contract file of the
/// operation is the source of these facts; the engine has no list of names.
#[derive(Debug)]
pub struct OpInfo {
    /// The name of the contract of the operation, such as `core`.
    pub contract: &'static str,
    /// The name of the operation in its contract, such as `exec`.
    pub name: &'static str,
    /// The names of the arguments, in the order of the contract.
    pub args: &'static [&'static str],
    /// Whether the operation belongs to the interface `host`, so that its
    /// events name a machine.
    pub host: bool,
    /// The type of every result of the operation: the common fields, then
    /// `output`, then the result fields of the contract. A step without an
    /// output has Missing in `output`.
    pub result: &'static RecordType,
    /// The default deadline of the contract in nanoseconds, the key
    /// `timeout`: [`DEFAULT_TIMEOUT`] when the contract names none, and
    /// `None` for `timeout: none` (execution.md, section 3.5).
    pub timeout: Option<i64>,
    /// The capability `reconciliation`: another try is safe after an
    /// unknown outcome (operations.md, section 2.1).
    pub reconciliation: bool,
    /// The operation of which this one is a form, the contract key
    /// `formOf`: `exec` for `probe`. Events name that operation, as the
    /// calls of a conformance case do (conformance/README.md).
    pub form_of: Option<&'static str>,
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

static ERROR_FIELDS: [StrRef; 3] = [
    StrRef::new("code"),
    StrRef::new("name"),
    StrRef::new("message"),
];

/// The record type `Error` of operations.md, section 1.2.
pub static ERROR_TYPE: RecordType = RecordType::new("Error", &ERROR_FIELDS);

/// Makes a value of the type `Error`.
pub fn error_value(code: Code, message: &str) -> Value {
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
    /// The result fields of the contract, in its order. An absent field is
    /// Missing. An empty vector means that every field is absent.
    pub fields: Vec<Value>,
}

impl Outcome {
    /// A success that changed what `changed` says, with the result fields.
    pub fn success(changed: Option<bool>, fields: Vec<Value>) -> Outcome {
        Outcome {
            failure: None,
            changed,
            fields,
        }
    }

    /// A failure without result fields.
    pub fn failure(failure: Failure, changed: Option<bool>) -> Outcome {
        Outcome {
            failure: Some(failure),
            changed,
            fields: Vec::new(),
        }
    }
}

/// The bound arguments of an invocation, by the index of the contract. An
/// argument that the invocation does not give is Missing; the operation
/// applies the default of its contract.
#[derive(Clone, Debug, Default)]
pub struct Args {
    values: Vec<Value>,
}

impl Args {
    /// Arguments for an operation with `count` arguments, all Missing.
    pub fn new(count: usize) -> Args {
        Args {
            values: vec![Value::MISSING; count],
        }
    }

    /// The argument at `index`.
    pub fn get(&self, index: usize) -> &Value {
        &self.values[index]
    }

    /// Sets the argument at `index`.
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
    pub message: String,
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

/// An operation: the primitive work of a step.
pub trait Operation: Send + Sync {
    /// The facts about the operation.
    fn info(&self) -> &'static OpInfo;

    /// Checks the bound arguments against the limits of the contract before
    /// the operation starts. An error becomes `RCL4005` at the value of the
    /// argument, and the operation does not start.
    fn check(&self, args: &Args) -> Result<(), ArgError> {
        let _ = args;
        Ok(())
    }

    /// Checks the target before each try. Returning true before the first
    /// try skips the operation without publishing a start event; before a
    /// later try it ends the tries, and the failure of the last one stands.
    /// A failure of the check starts no try and ends the execution.
    fn should_skip(&self, _machine: &dyn Machine, _args: &Args) -> Result<bool, Failure> {
        Ok(false)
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
}

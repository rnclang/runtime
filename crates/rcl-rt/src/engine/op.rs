//! The interface of an operation, and the result record that the engine
//! builds around what an operation does (operations.md, section 1).

use crate::clock::Clock;
use crate::diag::Code;
use crate::value::{RecordType, StrRef, Value};

/// The facts about an operation that the engine needs. Each operation has
/// one constant of this type next to its code. The contract file of the
/// operation is the source of these facts; the engine has no list of names.
#[derive(Debug)]
pub struct OpInfo {
    /// The name of the operation in its contract, such as `exec`.
    pub name: &'static str,
    /// The names of the arguments, in the order of the contract.
    pub args: &'static [&'static str],
    /// Whether the operation belongs to the interface `host`, so that its
    /// events name a machine.
    pub host: bool,
    /// The type of the result of an invocation without an output.
    pub result: &'static RecordType,
    /// The type of the result of an invocation with an output: the same
    /// fields, with `output` after `error`.
    pub result_with_output: &'static RecordType,
}

impl OpInfo {
    /// The index of the argument `name` in the order of the contract.
    pub fn arg_index(&self, name: &str) -> Option<usize> {
        self.args.iter().position(|a| *a == name)
    }

    /// The number of result fields that the contract declares.
    pub fn result_fields(&self) -> usize {
        self.result.len() - COMMON_FIELDS
    }
}

/// The number of common fields of a result, from `status` to `error`.
pub const COMMON_FIELDS: usize = 9;

/// Declares the two result types of an operation: the common fields of
/// operations.md, section 1.1, then `output` for the second one, then the
/// result fields of the contract.
///
/// ```
/// rcl_rt::result_types!(EXAMPLE, EXAMPLE_OUT, "example", ["value"]);
/// assert_eq!(EXAMPLE.len(), 10);
/// assert_eq!(EXAMPLE_OUT.index("output"), Some(9));
/// assert_eq!(EXAMPLE_OUT.index("value"), Some(10));
/// ```
#[macro_export]
macro_rules! result_types {
    ($plain:ident, $with_output:ident, $name:literal, [$($field:literal),* $(,)?]) => {
        /// The result type of the operation without an output.
        pub static $plain: $crate::value::RecordType = $crate::value::RecordType::new(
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
                $($crate::value::StrRef::new($field),)*
            ],
        );
        /// The result type of the operation with an output.
        pub static $with_output: $crate::value::RecordType = $crate::value::RecordType::new(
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

/// How far an operation got (the field `outcome`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Progress {
    /// The operation did not start.
    NotStarted,
    /// The operation did its work.
    Completed,
    /// The engine cannot say how far it got.
    Unknown,
}

impl Progress {
    /// `"notStarted"`, `"completed"` or `"unknown"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Progress::NotStarted => "notStarted",
            Progress::Completed => "completed",
            Progress::Unknown => "unknown",
        }
    }
}

/// The failure of an operation: its code, a message, and how far it got.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Failure {
    /// The code, from the table of operations.md, section 7.
    pub code: Code,
    /// A text for people.
    pub message: String,
    /// The value of `outcome`.
    pub progress: Progress,
}

impl Failure {
    /// A failure.
    pub fn new(code: Code, progress: Progress, message: impl Into<String>) -> Failure {
        Failure {
            code,
            message: message.into(),
            progress,
        }
    }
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

    /// Performs one try.
    fn perform(&self, cx: &mut OpCx<'_>, args: &Args) -> Outcome;
}

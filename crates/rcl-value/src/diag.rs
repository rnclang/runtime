//! Codes of diagnostics, positions in the source, and the error of an
//! evaluation.
//!
//! The codes are those of `spec/diagnostics.yaml`. The runtime knows the
//! codes that it can report: errors of evaluation (`RCL4xxx`), failures of
//! operations (`RCL5xxx`) and errors of external data (`RCL6xxx`).

use std::fmt;

/// A code of the language, such as `RCL4001`.
///
/// The number is stored without the prefix. `Display` writes the prefix.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Code(pub u16);

impl Code {
    /// `RCL4001`: a result is outside the range of `int` or of `duration`.
    pub const INTEGER_OVERFLOW: Code = Code(4001);
    /// `RCL4002`: a division by zero.
    pub const DIVISION_BY_ZERO: Code = Code(4002);
    /// `RCL4003`: the result of a float operation is not a finite number.
    pub const NOT_FINITE: Code = Code(4003);
    /// `RCL4004`: a list has no element with this index.
    pub const INDEX_OUT_OF_RANGE: Code = Code(4004);
    /// `RCL4005`: a value is outside the limits of its argument.
    pub const INVALID_ARGUMENT: Code = Code(4005);
    /// `RCL4006`: a value cannot be parsed or converted.
    pub const CONVERSION_FAILED: Code = Code(4006);
    /// `RCL4007`: a map has two entries with the same key.
    pub const DUPLICATE_KEY: Code = Code(4007);
    /// `RCL4009`: a value of the type `any` does not have the type that an
    /// access needs.
    pub const DYNAMIC_TYPE_MISMATCH: Code = Code(4009);
    /// `RCL4010`: the match has no fitting case and no fallback.
    pub const NO_MATCHING_CASE: Code = Code(4010);
    /// `RCL4011`: a computed regular expression is not valid.
    pub const INVALID_COMPUTED_PATTERN: Code = Code(4011);
    /// `RCL4012`: a value or a computation exceeds a limit of the runtime.
    pub const LIMIT_EXCEEDED: Code = Code(4012);
    /// `RCL4014`: a value with a line break is inserted beside other text of
    /// a line.
    pub const LINE_BREAK_IN_VALUE: Code = Code(4014);
    /// `RCL5001`: the operation `fail` ran.
    pub const EXPLICIT_FAILURE: Code = Code(5001);
    /// `RCL5003`: an operation did not end before its deadline.
    pub const TIMEOUT: Code = Code(5003);
    /// `RCL5004`: the run was canceled while an operation ran.
    pub const CANCELED: Code = Code(5004);
    /// `RCL5005`: the condition `failedWhen` of an operation was true.
    pub const CONDITION_FAILED: Code = Code(5005);
    /// `RCL5006`: an operation failed in a way that has no code of its own.
    pub const OPERATION_FAILED: Code = Code(5006);
    /// `RCL5007`: a state operation has no tool for the operating system of
    /// the machine.
    pub const UNSUPPORTED_SYSTEM: Code = Code(5007);
    /// `RCL5008`: data is larger than the limit of the operation.
    pub const DATA_TOO_LARGE: Code = Code(5008);
    /// `RCL5009`: a prompt has no terminal and no `default`.
    pub const NO_TERMINAL: Code = Code(5009);
    /// `RCL5010`: `reboot` ran on the machine of the program, and asks its
    /// caller for the restart.
    pub const RESTART_NEEDED: Code = Code(5010);
    /// `RCL5101`: a process ended with an exit code that is not accepted.
    pub const UNACCEPTED_EXIT_CODE: Code = Code(5101);
    /// `RCL5102`: no program has the name or the path that the operation gives.
    pub const PROGRAM_NOT_FOUND: Code = Code(5102);
    /// `RCL5103`: a program or its working directory cannot be used.
    pub const START_FAILED: Code = Code(5103);
    /// `RCL5104`: a process was ended by a signal.
    pub const ENDED_BY_SIGNAL: Code = Code(5104);
    /// `RCL5201`: nothing has the path, or the directory of a new entry is
    /// missing.
    pub const FILE_NOT_FOUND: Code = Code(5201);
    /// `RCL5202`: the system does not allow the operation on a path.
    pub const PERMISSION_DENIED: Code = Code(5202);
    /// `RCL5203`: the entry at a path is of another kind.
    pub const WRONG_FILE_KIND: Code = Code(5203);
    /// `RCL5204`: another failure of the file system.
    pub const FILE_ERROR: Code = Code(5204);
    /// `RCL5205`: content or a name is not valid UTF-8.
    pub const NOT_TEXT: Code = Code(5205);
    /// `RCL5206`: the command of `validate` refused a new file.
    pub const VALIDATION_FAILED: Code = Code(5206);
    /// `RCL5301`: the machine of a session cannot be reached.
    pub const HOST_UNREACHABLE: Code = Code(5301);
    /// `RCL5302`: the key of the machine is not the expected one.
    pub const HOST_KEY_REJECTED: Code = Code(5302);
    /// `RCL5303`: the machine does not accept the user.
    pub const AUTHENTICATION_FAILED: Code = Code(5303);
    /// `RCL5304`: the connection ended while the operation ran.
    pub const CONNECTION_LOST: Code = Code(5304);
    /// `RCL5305`: `sudo` refused to run the operation as the other user.
    pub const ELEVATION_FAILED: Code = Code(5305);
    /// `RCL5306`: the machine does not allow a connection through its
    /// session.
    pub const FORWARDING_REFUSED: Code = Code(5306);
    /// `RCL5307`: the system of the machine is not that of the profile of
    /// the session, or the machine does not name its system.
    pub const SYSTEM_MISMATCH: Code = Code(5307);
    /// `RCL5501`: the server of a network operation, or the proxy in front
    /// of it, was not reached.
    pub const SERVER_UNREACHABLE: Code = Code(5501);
    /// `RCL5502`: the certificate of the server is not trusted.
    pub const SERVER_NOT_TRUSTED: Code = Code(5502);
    /// `RCL5503`: the server answered with a status that is not accepted.
    pub const UNACCEPTED_STATUS: Code = Code(5503);
    /// `RCL5505`: the connection ended before the answer was complete.
    pub const TRANSFER_INTERRUPTED: Code = Code(5505);
    /// `RCL5506`: the content that was fetched does not have the digest of `sha256`.
    pub const DIGEST_MISMATCH: Code = Code(5506);
    /// `RCL6101`: a document is not valid JSON or YAML.
    pub const MALFORMED_DOCUMENT: Code = Code(6101);
    /// `RCL6102`: a mapping in a document has the same key twice.
    pub const DUPLICATE_DOCUMENT_KEY: Code = Code(6102);
    /// `RCL6103`: a value of a document does not fit its type.
    pub const INVALID_EXTERNAL_DATA: Code = Code(6103);
    /// `RCL6104`: the pointer does not select a value.
    pub const PATH_NOT_FOUND: Code = Code(6104);
    /// `RCL6105`: a document uses a feature that is not supported.
    pub const UNSUPPORTED_DOCUMENT: Code = Code(6105);

    /// The name of the code in `spec/diagnostics.yaml`, such as
    /// `IntegerOverflow`. The field `name` of the type `Error` holds it.
    /// An unknown code has the name `""`.
    pub fn name(self) -> &'static str {
        match self.0 {
            4001 => "IntegerOverflow",
            4002 => "DivisionByZero",
            4003 => "NotFinite",
            4004 => "IndexOutOfRange",
            4005 => "InvalidArgument",
            4006 => "ConversionFailed",
            4007 => "DuplicateKey",
            4009 => "DynamicTypeMismatch",
            4010 => "NoMatchingCase",
            4011 => "InvalidComputedPattern",
            4012 => "LimitExceeded",
            4013 => "ValueNotKept",
            4014 => "LineBreakInValue",
            5001 => "ExplicitFailure",
            5002 => "NoPrivateDelivery",
            5003 => "Timeout",
            5004 => "Canceled",
            5005 => "ConditionFailed",
            5006 => "OperationFailed",
            5007 => "UnsupportedSystem",
            5008 => "DataTooLarge",
            5009 => "NoTerminal",
            5010 => "RestartNeeded",
            5101 => "UnacceptedExitCode",
            5102 => "ProgramNotFound",
            5103 => "StartFailed",
            5104 => "EndedBySignal",
            5201 => "FileNotFound",
            5202 => "PermissionDenied",
            5203 => "WrongFileKind",
            5204 => "FileError",
            5205 => "NotText",
            5206 => "ValidationFailed",
            5301 => "HostUnreachable",
            5302 => "HostKeyRejected",
            5303 => "AuthenticationFailed",
            5304 => "ConnectionLost",
            5305 => "ElevationFailed",
            5306 => "ForwardingRefused",
            5307 => "SystemMismatch",
            5401 => "UnknownOutcome",
            5501 => "ServerUnreachable",
            5502 => "ServerNotTrusted",
            5503 => "UnacceptedStatus",
            5504 => "RequestRefused",
            5505 => "TransferInterrupted",
            5506 => "DigestMismatch",
            6101 => "MalformedDocument",
            6102 => "DuplicateDocumentKey",
            6103 => "InvalidExternalData",
            6104 => "PathNotFound",
            6105 => "UnsupportedDocument",
            _ => "",
        }
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RCL{:04}", self.0)
    }
}

/// A position in the source of a scenario.
///
/// It is an index into the table of positions of the program, which holds
/// the file, the line and the column. Generated code and the interpreter pass
/// the index; the engine resolves it when it reports an error.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Pos(pub u32);

impl Pos {
    /// No position. A runtime function that has none to give uses it.
    pub const NONE: Pos = Pos(u32::MAX);
}

/// An error of an evaluation: a code, the position of the source that failed,
/// and a message for people. The message is not normative.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct EvalError {
    /// The code.
    pub code: Code,
    /// The position that `spec/diagnostics.yaml` gives for the code.
    pub pos: Pos,
    /// A text for people.
    pub message: String,
    /// Call sites of `render`, starting with the innermost call.
    pub render_calls: Vec<Pos>,
}

impl EvalError {
    /// Makes an error.
    pub fn new(code: Code, pos: Pos, message: impl Into<String>) -> EvalError {
        EvalError {
            code,
            pos,
            message: message.into(),
            render_calls: Vec::new(),
        }
    }
}

impl fmt::Display for EvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for EvalError {}

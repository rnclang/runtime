//! The C interface of the runtime, version 1 (design/architecture.md,
//! section 5). docs/abi.md lists every function.
//!
//! Rules:
//!
//! - Every function has C linkage and a name that starts with `rcl_`.
//! - A parameter is a pointer, an `i32`, an `i64` or a `double`. No
//!   structure is passed by value.
//! - A function that gives a value writes it to its last parameter, `out`.
//!   `out` points to a value that is valid, Missing at least; the old value
//!   is dropped.
//! - A function that can fail takes the context and the index of a position
//!   first, and returns 0 for a value or 1 for an error, which it stored in
//!   the context. `rcl_map_new` takes an index for each key.
//! - Tables have fields of pointer size only ([`tables`]).
//!
//! The functions trust their caller, generated code that a checked plan
//! produced: pointers are valid, strings are UTF-8, indexes are in range.
//! That is why most of them are `unsafe`.

mod collect;
mod function;
mod library;
mod operator;
mod render;
mod selection;
mod suite;
pub mod tables;
mod types;

use std::ffi::{CStr, OsString, c_char};
use std::os::unix::ffi::OsStringExt;

use crate::cli::{self, Parameter};
use crate::diag::Pos;
use crate::engine::{Cx, Frame, OpInfo, Operation};
use crate::host::Unused;
use crate::ops;
use crate::session::{SessionInfo, SessionType};
use crate::value::{RecordType, Value};

pub use collect::{RclFragment, rcl_block_build, rcl_collect};
pub use function::*;
pub use library::{
    RclHosts, RclRequest, RclRun, RclSecret, RclText, rcl_library_cancel, rcl_library_create,
    rcl_library_describe, rcl_library_destroy, rcl_library_hosts, rcl_library_perform,
    rcl_library_result,
};
pub use operator::{
    rcl_any_field, rcl_any_index, rcl_datetime_add, rcl_datetime_diff, rcl_datetime_sub,
    rcl_duration_add, rcl_duration_div, rcl_duration_mul, rcl_duration_neg, rcl_duration_ratio,
    rcl_duration_sub, rcl_float_add, rcl_float_div, rcl_float_mul, rcl_float_neg, rcl_float_sub,
    rcl_ge, rcl_gt, rcl_in_list, rcl_in_map, rcl_int_add, rcl_int_div, rcl_int_mul, rcl_int_neg,
    rcl_int_rem, rcl_int_sub, rcl_is_missing, rcl_is_null, rcl_is_type, rcl_le, rcl_list_index,
    rcl_lt, rcl_map_index, rcl_narrow, rcl_one_line, rcl_v_known,
};
pub use render::{RclBinding, RclTemplate, rcl_render};
pub use selection::rcl_match;
pub use tables::{
    RclArg, RclHandler, RclManages, RclModule, RclParam, RclPosition, RclProgram, RclProp, RclRead,
    RclSel, RclSelStep, RclSeq, RclSource, RclStep, RclTag, RclTest, Thunk,
};
pub use types::{RclMember, RclType, TYPE_KINDS};

/// An operation as a symbol of the runtime. A step table holds the address
/// of such a symbol.
pub type OpRef = &'static dyn Operation;

/// The operation `message`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_message: OpRef = &crate::op::MESSAGE;

/// The operation `exec`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_exec: OpRef = &crate::op::EXEC;

/// The operation `probe`, a form of `exec` that only reads.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_probe: OpRef = &crate::op::PROBE;

/// The operation `sleep`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_sleep: OpRef = &crate::op::SLEEP;

/// The operation `fail`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_fail: OpRef = &crate::op::FAIL;

/// The operation `fs.read`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_fs_read: OpRef = &crate::op::FS_READ;

/// The operation `fs.bytes`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_fs_bytes: OpRef = &crate::op::FS_BYTES;

/// The operation `fs.stream`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_fs_stream: OpRef = &crate::op::FS_STREAM;

/// The operation `fs.stat`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_fs_stat: OpRef = &crate::op::FS_STAT;

/// The operation `fs.list`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_fs_list: OpRef = &crate::op::FS_LIST;

/// The operation `file`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_file: OpRef = &crate::op::FILE;

/// The operation `directory`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_directory: OpRef = &crate::op::DIRECTORY;

/// The operation `link`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_link: OpRef = &crate::op::LINK;

/// The operation `prompt`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_prompt: OpRef = &crate::op::PROMPT;

/// The operation `prompt.secret`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_prompt_secret: OpRef = &crate::op::PROMPT_SECRET;

/// The operation `random.string`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_random_string: OpRef = &crate::op::RANDOM_STRING;

/// The operation `reboot`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_reboot: OpRef = &crate::op::REBOOT;

/// The operation `http.get`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_http_get: OpRef = &crate::op::HTTP_GET;

/// The operation `http.post`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_http_post: OpRef = &crate::op::HTTP_POST;

/// The operation `http.put`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_http_put: OpRef = &crate::op::HTTP_PUT;

/// The operation `http.patch`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_http_patch: OpRef = &crate::op::HTTP_PATCH;

/// The operation `http.delete`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_http_delete: OpRef = &crate::op::HTTP_DELETE;

/// The operation `http.check`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_http_check: OpRef = &crate::op::HTTP_CHECK;

/// The operation `net.check`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_net_check: OpRef = &crate::op::NET_CHECK;

/// The operation `net.download`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_net_download: OpRef = &crate::op::NET_DOWNLOAD;

/// The operation `net.upload`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_op_net_upload: OpRef = &crate::op::NET_UPLOAD;

/// A session type as a symbol of the runtime. A session row holds the
/// address of such a symbol (design/runtime.md, section 13.15).
pub type SessionRef = &'static dyn SessionType;

/// The session type `local`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_session_local: SessionRef = &crate::session::local::LOCAL;

/// The session type `sudo`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_session_sudo: SessionRef = &crate::session::sudo::SUDO;

/// The session type `ssh`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_session_ssh: SessionRef = &crate::session::ssh::SSH;

/// The code that selects the steps of a run by their tags. Only the table of
/// a program with tags holds the address of this symbol, so no other program
/// holds the code (design/runtime.md, section 13.25).
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
#[allow(non_upper_case_globals)] // The name of a C symbol.
pub static rcl_selection: tables::Selection = tables::SELECTION;

/// The symbols of the session types with their facts, for `abi.json` of a
/// pack.
pub fn sessions() -> [(&'static str, &'static SessionInfo); 3] {
    [
        ("rcl_session_local", rcl_session_local.info()),
        ("rcl_session_sudo", rcl_session_sudo.info()),
        ("rcl_session_ssh", rcl_session_ssh.info()),
    ]
}

/// The symbols of the operations with their facts, for `abi.json` of a
/// pack. `cargo xtask pack` checks that the bitcode defines these symbols
/// and those of [`sessions`], and no other.
pub fn operations() -> [(&'static str, &'static OpInfo); 26] {
    [
        ("rcl_op_message", rcl_op_message.info()),
        ("rcl_op_exec", rcl_op_exec.info()),
        ("rcl_op_probe", rcl_op_probe.info()),
        ("rcl_op_sleep", rcl_op_sleep.info()),
        ("rcl_op_fail", rcl_op_fail.info()),
        ("rcl_op_fs_read", rcl_op_fs_read.info()),
        ("rcl_op_fs_bytes", rcl_op_fs_bytes.info()),
        ("rcl_op_fs_stream", rcl_op_fs_stream.info()),
        ("rcl_op_fs_stat", rcl_op_fs_stat.info()),
        ("rcl_op_fs_list", rcl_op_fs_list.info()),
        ("rcl_op_file", rcl_op_file.info()),
        ("rcl_op_directory", rcl_op_directory.info()),
        ("rcl_op_link", rcl_op_link.info()),
        ("rcl_op_prompt", rcl_op_prompt.info()),
        ("rcl_op_prompt_secret", rcl_op_prompt_secret.info()),
        ("rcl_op_random_string", rcl_op_random_string.info()),
        ("rcl_op_reboot", rcl_op_reboot.info()),
        ("rcl_op_http_get", rcl_op_http_get.info()),
        ("rcl_op_http_post", rcl_op_http_post.info()),
        ("rcl_op_http_put", rcl_op_http_put.info()),
        ("rcl_op_http_patch", rcl_op_http_patch.info()),
        ("rcl_op_http_delete", rcl_op_http_delete.info()),
        ("rcl_op_http_check", rcl_op_http_check.info()),
        ("rcl_op_net_check", rcl_op_net_check.info()),
        ("rcl_op_net_download", rcl_op_net_download.info()),
        ("rcl_op_net_upload", rcl_op_net_upload.info()),
    ]
}

/// The number of the interface. A generated module calls it, so a module
/// for another number does not link.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub extern "C" fn rcl_abi_1() {}

/// Runs a program: binds its command line, runs its entry scenario, and
/// gives the exit status. `main` of a generated module calls it.
///
/// # Safety
///
/// `argv` holds `argc` C strings, as `main` receives them. `program` points
/// to a program table whose constants live for the whole run.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_run(
    argc: i32,
    argv: *const *const c_char,
    program: *const RclProgram,
) -> i32 {
    // SAFETY: by the contract of the function.
    unsafe { run(argc, argv, program, |params| params) }
}

/// [`rcl_run`] for a program whose entry scenario has a parameter of the
/// type `Inventory`: `--inventory` names the file of its hosts.
///
/// # Safety
///
/// As for [`rcl_run`].
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_run_inventory(
    argc: i32,
    argv: *const *const c_char,
    program: *const RclProgram,
) -> i32 {
    // SAFETY: by the contract of the function.
    unsafe { run(argc, argv, program, cli::with_inventory) }
}

/// Runs a program whose parameters `params` completes.
///
/// # Safety
///
/// As for [`rcl_run`].
unsafe fn run(
    argc: i32,
    argv: *const *const c_char,
    program: *const RclProgram,
    params: impl FnOnce(Vec<Parameter>) -> Vec<Parameter>,
) -> i32 {
    // SAFETY: the caller passes `argc` valid C strings.
    let (name, args) = unsafe { command_line(argc, argv) };
    // SAFETY: the caller passes a valid program table.
    let (sources, (program, rows, machine)) = unsafe {
        (
            tables::sources(&*program),
            tables::load_with_machine(&*program),
        )
    };
    let machine = machine.unwrap_or(&Unused);
    cli::main(&name, &program, &sources, &params(rows), &args, machine)
}

/// Runs one case of a program of cases: reads `{"case": N, "args": {...}}`
/// from standard input, binds the arguments in the notation of values.md,
/// section 16, to the parameters of program N, runs it, and writes its
/// output in the same notation (conformance/README.md, "Starting a case").
/// `main` of a module that the conformance harness builds calls it.
///
/// # Safety
///
/// `argv` holds `argc` C strings, as `main` receives them. `programs`
/// points to `count` pointers to program tables, one for each case in the
/// order of the cases, whose constants live for the whole run. `hosts` is
/// `Some(rcl_library_hosts)` if any case takes an `Inventory` parameter
/// and `None` otherwise.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_run_case(
    argc: i32,
    argv: *const *const c_char,
    programs: *const *const RclProgram,
    count: i64,
    hosts: Option<RclHosts>,
) -> i32 {
    // SAFETY: the caller passes `argc` valid C strings.
    let (name, args) = unsafe { command_line(argc, argv) };
    let count = usize::try_from(count).unwrap_or(0);
    let load = |case: usize| {
        assert!(case < count, "the case {case} is outside the table");
        // SAFETY: the caller passes `count` valid program tables.
        unsafe {
            let table = &**programs.add(case);
            let (program, params) = tables::load(table);
            (
                tables::sources(table),
                program,
                library::completed(params, hosts),
            )
        }
    };
    cli::case::run(&name, count, &load, &args)
}

/// The name of a program and its arguments after the first one.
///
/// The program is named by its first argument as it is, so that
/// `runcil run` can pass `runcil run <path>` there.
///
/// # Safety
///
/// `argv` holds `argc` valid C strings.
unsafe fn command_line(argc: i32, argv: *const *const c_char) -> (String, Vec<OsString>) {
    let count = usize::try_from(argc).unwrap_or(0);
    let mut args = Vec::with_capacity(count);
    for i in 0..count {
        // SAFETY: by the contract of the function.
        let arg = unsafe { CStr::from_ptr(*argv.add(i)) };
        args.push(OsString::from_vec(arg.to_bytes().to_vec()));
    }
    let name = args
        .first()
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_else(|| "program".to_owned());
    let rest = args.get(1..).unwrap_or_default().to_vec();
    (name, rest)
}

/// Runs the checks of a test program. Return 1 if any check failed.
///
/// # Safety
///
/// Each table holds the given number of rows and may be null if empty.
/// The positions and names refer to constant UTF-8. Each test points to
/// a generated comparison function with the signature [`Thunk`]. All
/// position indexes are valid and all constants live for the whole run.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_run_tests(
    positions: *const RclPosition,
    position_count: i64,
    tests: *const RclTest,
    test_count: i64,
) -> i32 {
    cli::descriptors::fill();
    // SAFETY: the caller supplies valid tables, strings and functions.
    unsafe {
        let positions = slice(positions, position_count);
        let tests = slice(tests, test_count);
        suite::run(positions, tests, &mut std::io::stderr().lock())
    }
}

/// Writes null.
///
/// # Safety
///
/// `out` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_null(out: *mut Value) {
    // SAFETY: by the contract of the function.
    unsafe { *out = Value::NULL };
}

/// Writes the unknown value of a dry run.
///
/// # Safety
///
/// `out` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_unknown(out: *mut Value) {
    // SAFETY: by the contract of the function.
    unsafe { *out = Value::UNKNOWN };
}

/// Writes a bool: false for 0, true for anything else.
///
/// # Safety
///
/// `out` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_bool(b: i32, out: *mut Value) {
    // SAFETY: by the contract of the function.
    unsafe { *out = Value::bool(b != 0) };
}

/// Writes an int.
///
/// # Safety
///
/// `out` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_int(n: i64, out: *mut Value) {
    // SAFETY: by the contract of the function.
    unsafe { *out = Value::int(n) };
}

/// Writes a duration in signed nanoseconds.
///
/// # Safety
///
/// `out` points to an initialized value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_duration(nanos: i64, out: *mut Value) {
    // SAFETY: the caller provides a live, exclusive slot.
    unsafe { *out = Value::duration(nanos) };
}

/// Writes a datetime from Unix seconds and the nanoseconds within
/// that second. An invalid pair leaves the slot unchanged.
///
/// # Safety
///
/// `out` points to an initialized value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_datetime(seconds: i64, nanos: u32, out: *mut Value) {
    if let Some(value) = Value::datetime(seconds, nanos) {
        // SAFETY: the caller provides a live, exclusive slot.
        unsafe { *out = value };
    }
}

/// Writes a finite binary64 literal from its bits. A non-finite bit
/// pattern leaves the slot unchanged.
///
/// # Safety
///
/// `out` points to an initialized value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_float(bits: u64, out: *mut Value) {
    if let Some(value) = Value::float(f64::from_bits(bits)) {
        // SAFETY: the caller provides a live, exclusive slot.
        unsafe { *out = value };
    }
}

/// Writes a string that points to `len` bytes at `bytes` and copies
/// nothing.
///
/// # Safety
///
/// The bytes are UTF-8, a constant of the module that lives for the whole
/// program. `out` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_str(bytes: *const u8, len: i64, out: *mut Value) {
    let len = usize::try_from(len).expect("a length is not negative");
    // SAFETY: by the contract of the function.
    unsafe { *out = Value::from_static_bytes(bytes, len) };
}

/// Borrow the contents of a binary resource without interpreting its bytes.
///
/// # Safety
///
/// `bytes` points to `len` immutable bytes for the lifetime of the program.
/// It may be null for length zero. `out` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_bytes(bytes: *const u8, len: i64, out: *mut Value) {
    // SAFETY: the module's constants outlive all copies of the value.
    unsafe { *out = Value::static_binary(slice(bytes, len)) };
}

/// Writes a copy of `src`.
///
/// # Safety
///
/// `src` and `out` point to valid values.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_copy(src: *const Value, out: *mut Value) {
    // SAFETY: by the contract of the function.
    unsafe { *out = (*src).clone() };
}

/// Drops a value and leaves Missing in its place.
///
/// # Safety
///
/// `v` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_drop(v: *mut Value) {
    // SAFETY: by the contract of the function.
    unsafe { *v = Value::MISSING };
}

/// Writes a list of copies of `count` values at `items`.
///
/// # Safety
///
/// `items` points to `count` valid values, or `count` is 0. `out` points to
/// a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_list_new(items: *const Value, count: i64, out: *mut Value) {
    // SAFETY: by the contract of the function.
    let items = unsafe { slice(items, count) };
    // SAFETY: by the contract of the function.
    unsafe { *out = Value::list(items.to_vec()) };
}

/// Writes one list with the elements of `count` lists at `lists`, in their
/// order. The generator uses it for a command line in which a
/// `list[string]` spreads into words (design/architecture.md, section 5.7).
///
/// # Panics
///
/// If a value is not a list. The checker gave every part this type.
///
/// # Safety
///
/// `lists` points to `count` valid values, or `count` is 0. `out` points to
/// a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_list_concat(lists: *const Value, count: i64, out: *mut Value) {
    // SAFETY: by the contract of the function.
    let lists = unsafe { slice(lists, count) };
    let mut items = Vec::new();
    for list in lists {
        items.extend_from_slice(list.as_list().expect("a part of a joined list is a list"));
    }
    // SAFETY: by the contract of the function.
    unsafe { *out = Value::list(items) };
}

/// Writes a map of copies of `count` entries. `entries` holds two values
/// for each entry: a key, which is a string, and then its value.
/// `positions` holds the index of the position of each key. Two keys that
/// are equal are `RCL4007` at the position of the later one
/// (design/architecture.md, section 5.7).
///
/// # Safety
///
/// `ctx` is the context that the engine passed. `positions` points to
/// `count` indexes and `entries` to `2 * count` valid values, or `count` is
/// 0. `out` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_map_new(
    ctx: *mut Cx,
    positions: *const i32,
    entries: *const Value,
    count: i64,
    out: *mut Value,
) -> i32 {
    // SAFETY: by the contract of the function.
    let positions: Vec<Pos> = unsafe { slice(positions, count) }
        .iter()
        .map(|p| position(*p))
        .collect();
    let values = count.checked_mul(2).expect("a count of entries fits");
    // SAFETY: by the contract of the function.
    let entries = unsafe { slice(entries, values) }
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[key, value]| (key.clone(), value.clone()))
        .collect();
    let result = ops::map_new(entries, &positions);
    // SAFETY: by the contract of the function.
    unsafe { store(ctx, result, out) }
}

/// Gives a pointer to the variable at `depth` and `slot`. The depth counts
/// outward from `frame`: 0 is that frame, 1 is the frame around it. The
/// engine owns the variable: the caller reads it and never writes it.
///
/// # Safety
///
/// `frame` is the frame that the engine passed to the function. The checker
/// gave the depth and the slot.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_frame_get(
    frame: *const Frame<'_>,
    depth: i64,
    slot: i64,
) -> *const Value {
    let depth = usize::try_from(depth).expect("a depth is not negative");
    let slot = usize::try_from(slot).expect("a slot is not negative");
    // SAFETY: by the contract of the function.
    unsafe { (*frame).get(depth, slot) }
}

/// Copies the predeclared record `run` (language.md, section 6.4): the
/// fields `started`, `id` and `dryRun`, in this order. It is the same
/// everywhere in one run.
///
/// # Safety
///
/// `ctx` is the context that the engine passed to the function. `out`
/// points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_run_record(ctx: *const Cx, out: *mut Value) {
    // SAFETY: the engine owns the context and the caller owns the output.
    unsafe { *out = (*ctx).run().clone() };
}

/// Copies the caller's argument. An omitted argument gives Missing even
/// when its parameter has a default.
///
/// # Safety
///
/// `frame`, `depth` and `slot` meet the requirements of [`rcl_frame_get`].
/// The slot belongs to a parameter. `out` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_frame_arg(
    frame: *const Frame<'_>,
    depth: i64,
    slot: i64,
    out: *mut Value,
) {
    let depth = usize::try_from(depth).expect("a depth is not negative");
    let slot = usize::try_from(slot).expect("a slot is not negative");
    // SAFETY: the engine owns the frame and the caller owns the output.
    unsafe { *out = (*frame).argument(depth, slot) };
}

/// The truth of a value for `and`, `or`, `when` and `if`: 1 for `true`, 0
/// otherwise.
///
/// # Safety
///
/// `v` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_v_truth(v: *const Value) -> i32 {
    // SAFETY: by the contract of the function.
    i32::from(ops::truth(unsafe { &*v }))
}

/// `a == b`.
///
/// # Safety
///
/// `a`, `b` and `out` point to valid values.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_eq(a: *const Value, b: *const Value, out: *mut Value) {
    // SAFETY: by the contract of the function.
    unsafe { *out = ops::eq(&*a, &*b) };
}

/// `a != b`.
///
/// # Safety
///
/// `a`, `b` and `out` point to valid values.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_ne(a: *const Value, b: *const Value, out: *mut Value) {
    // SAFETY: by the contract of the function.
    unsafe { *out = ops::ne(&*a, &*b) };
}

/// `not a`.
///
/// # Safety
///
/// `a` and `out` point to valid values.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_not(a: *const Value, out: *mut Value) {
    // SAFETY: by the contract of the function.
    unsafe { *out = ops::not(&*a) };
}

/// `a + b` for two strings.
///
/// # Safety
///
/// `a`, `b` and `out` point to valid values.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_str_concat(a: *const Value, b: *const Value, out: *mut Value) {
    // SAFETY: by the contract of the function.
    unsafe { *out = ops::str_concat(&*a, &*b) };
}

/// A string with insertions: the text forms of `count` parts, joined.
///
/// # Safety
///
/// `ctx` is the context that the engine passed. `parts` points to `count`
/// valid values, or `count` is 0. `out` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_str_build(
    ctx: *mut Cx,
    pos: i32,
    parts: *const Value,
    count: i64,
    out: *mut Value,
) -> i32 {
    let _ = (ctx, pos);
    // SAFETY: by the contract of the function.
    let parts = unsafe { slice(parts, count) };
    // SAFETY: by the contract of the function.
    unsafe { *out = ops::str_build(parts) };
    0
}

/// Writes a record. The field values are in declaration order. A Missing
/// value marks an absent field.
///
/// # Safety
///
/// `ty` points to a record type. It, its array of field names and all
/// UTF-8 bytes they refer to are immutable constants of the program.
/// `fields` holds one valid value per field, or may be null for an empty
/// record. `out` points to a valid value.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_rec_new(ty: *const RecordType, fields: *const Value, out: *mut Value) {
    // SAFETY: the type and its contents live for the whole program.
    let ty = unsafe { &*ty };
    // SAFETY: the caller passes one value for each field of the type.
    let fields = unsafe { tables::items(fields, ty.len()) };
    // SAFETY: the caller owns the output.
    unsafe { *out = Value::record(ty, fields.to_vec()) };
}

/// The field at `index` of a record, such as the result of a step. A field
/// that is absent is Missing.
///
/// # Safety
///
/// `rec` and `out` point to valid values.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_rec_get(rec: *const Value, index: i64, out: *mut Value) {
    let index = usize::try_from(index).expect("an index is not negative");
    // SAFETY: by the contract of the function.
    unsafe { *out = ops::field(&*rec, index) };
}

fn position(pos: i32) -> Pos {
    u32::try_from(pos).map_or(Pos::NONE, Pos)
}

/// Stores the result of a function that can fail: the value in `out`, or
/// the error in the context. Gives the status.
///
/// # Safety
///
/// `ctx` and `out` are valid.
unsafe fn store(
    ctx: *mut Cx,
    result: Result<Value, crate::diag::EvalError>,
    out: *mut Value,
) -> i32 {
    match result {
        Ok(v) => {
            // SAFETY: by the contract of the function.
            unsafe { *out = v };
            0
        }
        Err(e) => {
            // SAFETY: by the contract of the function.
            unsafe { (*ctx).fail(e) };
            1
        }
    }
}

/// The slice of `count` items at `ptr`; empty for a count of 0, whatever
/// the pointer.
///
/// # Safety
///
/// `ptr` points to `count` valid items, or `count` is 0.
unsafe fn slice<'a, T>(ptr: *const T, count: i64) -> &'a [T] {
    let count = usize::try_from(count).expect("a count is not negative");
    if count == 0 {
        return &[];
    }
    // SAFETY: by the contract of the function.
    unsafe { std::slice::from_raw_parts(ptr, count) }
}

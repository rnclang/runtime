//! The functions of a scenario in a library (library.md of the
//! specification, sections 2 and 3). A module that the compiler makes for a
//! library holds the table `runcil_library`: `perform`, `cancel` and
//! `destroy` are functions of this file. `describe` and `create` are functions
//! of the module that add its program table, and `describe` and `result` give a
//! text by value, which no function of the runtime does.

use std::ffi::c_void;
use std::ops::Deref;
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};

use super::tables::{self, RclProgram};
use crate::cli::library::{Outcome, Request, apart, description, perform};
use crate::cli::{self, Parameter};
use crate::clock::{Canceler, SystemClock};
use crate::host::Unused;
use crate::secure::Wiped;

/// `runcil_text`: bytes without a zero at their end.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct RclText {
    /// The first byte. Null only if `length` is 0.
    pub bytes: *const u8,
    /// The number of the bytes.
    pub length: usize,
}

impl RclText {
    fn of(text: &str) -> RclText {
        RclText {
            bytes: text.as_ptr(),
            length: text.len(),
        }
    }

    /// A copy of the bytes.
    ///
    /// # Safety
    ///
    /// `bytes` points to `length` bytes, or `length` is 0.
    unsafe fn copy(self) -> Vec<u8> {
        // SAFETY: by the contract of the function.
        unsafe { array(self.bytes, self.length) }.to_vec()
    }
}

/// `runcil_secret`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct RclSecret {
    /// The name of the secret.
    pub name: RclText,
    /// Its value.
    pub value: RclText,
}

/// `runcil_request`: what a host gives to a run.
#[repr(C)]
#[derive(Debug)]
pub struct RclRequest {
    /// The argument file, in JSON.
    pub arguments: RclText,
    /// The secrets.
    pub secrets: *const RclSecret,
    /// The number of the secrets.
    pub secret_count: usize,
    /// The options.
    pub options: *const RclText,
    /// The number of the options.
    pub option_count: usize,
    /// The receiver of the events, or null.
    pub event: Option<unsafe extern "C" fn(*mut c_void, RclText)>,
    /// The first argument of `event`.
    pub context: *mut c_void,
}

/// [`rcl_library_hosts`], for the parameter `hosts` of the other functions.
pub type RclHosts = unsafe extern "C" fn(*mut c_void);

/// `runcil_run`: one run.
pub struct RclRun {
    program: Table,
    hosts: Option<RclHosts>,
    /// Until `perform` takes it.
    request: Mutex<Option<Request>>,
    receiver: Receiver,
    clock: SystemClock,
    canceler: Arc<Canceler>,
    outcome: Mutex<Option<Outcome>>,
}

/// The program table of a module.
#[derive(Clone, Copy)]
struct Table(&'static RclProgram);

// SAFETY: the table and what it points to are constants of the module.
unsafe impl Send for Table {}
// SAFETY: as above.
unsafe impl Sync for Table {}

impl Deref for Table {
    type Target = RclProgram;

    fn deref(&self) -> &RclProgram {
        self.0
    }
}

/// The function of the host that takes the events, with its context.
#[derive(Clone, Copy)]
struct Receiver(
    Option<unsafe extern "C" fn(*mut c_void, RclText)>,
    *mut c_void,
);

// SAFETY: a host allows a call of `event` on every thread, one at a time
// (library.md, section 5).
unsafe impl Send for Receiver {}
// SAFETY: as above.
unsafe impl Sync for Receiver {}

impl Receiver {
    fn call(self, event: &str) {
        if let Some(function) = self.0 {
            // SAFETY: the host gave the function with its context, and the
            // text lives for the call.
            unsafe { function(self.1, RclText::of(event)) }
        }
    }
}

/// The elements of an array of a host.
///
/// # Safety
///
/// `first` points to `count` elements, or `count` is 0.
unsafe fn array<'a, T>(first: *const T, count: usize) -> &'a [T] {
    match count {
        // The pointer of an empty array can be null.
        0 => &[],
        // SAFETY: by the contract of the function.
        _ => unsafe { std::slice::from_raw_parts(first, count) },
    }
}

/// The parameters `rows` of a program, with the reader of inventories if the
/// module names it.
pub(super) fn completed(mut rows: Vec<Parameter>, hosts: Option<RclHosts>) -> Vec<Parameter> {
    if let Some(hosts) = hosts {
        // SAFETY: `hosts` is `rcl_library_hosts`, which takes this vector.
        unsafe { hosts((&raw mut rows).cast()) };
    }
    rows
}

/// Gives a program the reader of inventory files. A library or a program
/// of cases names it as `hosts` if any entry takes an `Inventory` parameter.
/// The function only changes parameters of that type in the selected entry.
///
/// # Safety
///
/// `params` points to the vector of `completed`.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_library_hosts(params: *mut c_void) {
    // SAFETY: by the contract of the function.
    let params = unsafe { &mut *params.cast::<Vec<Parameter>>() };
    *params = cli::with_inventory(std::mem::take(params));
}

/// `describe`: writes the description of the program to `out`. `kept` is a
/// word of the module that starts as null. The text is made at the first
/// call and stays there.
///
/// # Safety
///
/// `program` is a valid program table whose constants live as long as the
/// library, `hosts` is null or `rcl_library_hosts`, and `out` is valid for a
/// write.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_library_describe(
    program: *const RclProgram,
    hosts: Option<RclHosts>,
    kept: &AtomicPtr<String>,
    out: *mut RclText,
) {
    let mut text = kept.load(Ordering::Acquire);
    if text.is_null() {
        // SAFETY: the caller passes a valid program table.
        let (sources, (program, rows)) =
            unsafe { (tables::sources(&*program), tables::load(&*program)) };
        let made = description(&program, &sources, &completed(rows, hosts));
        let made = Box::into_raw(Box::new(made));
        text =
            match kept.compare_exchange(ptr::null_mut(), made, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => made,
                Err(first) => {
                    // SAFETY: nobody else has seen this one.
                    drop(unsafe { Box::from_raw(made) });
                    first
                }
            };
    }
    // SAFETY: a text in `kept` is never changed or freed, and the caller
    // passes a valid `out`.
    unsafe { out.write(RclText::of(&*text)) }
}

/// `create`: a run that has not started. It copies the request.
///
/// # Safety
///
/// As for [`rcl_library_describe`], and `request` is a valid request.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_library_create(
    program: *const RclProgram,
    hosts: Option<RclHosts>,
    request: &RclRequest,
) -> *mut RclRun {
    // SAFETY: the texts and the arrays of a request are valid.
    let copied = unsafe {
        Request {
            arguments: request.arguments.copy(),
            secrets: array(request.secrets, request.secret_count)
                .iter()
                .map(|s| {
                    let name = String::from_utf8_lossy(&s.name.copy()).into_owned();
                    (name, Wiped(s.value.copy()))
                })
                .collect(),
            options: array(request.options, request.option_count)
                .iter()
                .map(|option| option.copy())
                .collect(),
        }
    };
    let clock = SystemClock::new();
    Box::into_raw(Box::new(RclRun {
        // SAFETY: the caller passes a valid table that lives long enough.
        program: Table(unsafe { &*program }),
        hosts,
        request: Mutex::new(Some(copied)),
        receiver: Receiver(request.event, request.context),
        canceler: clock.canceler(),
        clock,
        outcome: Mutex::new(None),
    }))
}

/// `perform`: runs the scenario and gives its exit status. A second call
/// gives the status of the first.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub extern "C" fn rcl_library_perform(run: &RclRun) -> i32 {
    let mut outcome = run.outcome.lock().unwrap_or_else(PoisonError::into_inner);
    let request = run
        .request
        .lock()
        .map_or(None, |mut request| request.take());
    if let Some(request) = request {
        *outcome = Some(apart(|| work(run, request)));
    }
    outcome.as_ref().map_or(cli::exit::FAILED, |o| o.status)
}

fn work(run: &RclRun, request: Request) -> Outcome {
    // SAFETY: `create` got a valid program table.
    let (sources, (program, rows, machine)) = unsafe {
        (
            tables::sources(&run.program),
            tables::load_with_machine(&run.program),
        )
    };
    perform(
        &program,
        &sources,
        &completed(rows, run.hosts),
        request,
        &run.clock,
        machine.unwrap_or(&Unused),
        &mut |event| run.receiver.call(event),
    )
}

/// `cancel`: cancels the run as the first signal cancels a program, and at
/// the second call ends the cleanup.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub extern "C" fn rcl_library_cancel(run: &RclRun) {
    run.canceler.request();
}

/// `result`: writes the result of the run to `out`, or an empty text before
/// its end.
///
/// # Safety
///
/// `out` is valid for a write.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_library_result(run: &RclRun, out: *mut RclText) {
    let outcome = match run.outcome.try_lock() {
        Ok(outcome) => Some(outcome),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    };
    let result = outcome.as_ref().and_then(|o| o.as_ref());
    // SAFETY: by the contract of the function. The text does not move and does
    // not change until `destroy`.
    unsafe { out.write(RclText::of(result.map_or("", |o| &o.result))) }
}

/// `destroy`: releases the run, if there is one.
///
/// # Safety
///
/// `run` is null or comes from [`rcl_library_create`], and nothing uses it
/// afterwards.
#[cfg_attr(feature = "pack-exports", unsafe(no_mangle))]
pub unsafe extern "C" fn rcl_library_destroy(run: *mut RclRun) {
    if !run.is_null() {
        // SAFETY: by the contract of the function.
        drop(unsafe { Box::from_raw(run) });
    }
}

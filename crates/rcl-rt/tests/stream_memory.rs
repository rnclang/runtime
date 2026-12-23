//! The memory of a copy does not grow with the file (network.md, section
//! 10.4, rule 5): 1 GiB goes from one machine to another in less than 64 MiB
//! of memory of the program.
//!
//! The tests are alone in this file, because the system counts the memory of
//! the whole program, and they run one after the other. The `real_` test
//! needs a server of SSH, as those of `ssh.rs` do.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use rcl_rt::clock::{SystemClock, Watch};
use rcl_rt::host::local::Local;
use rcl_rt::host::local::spawn::Spawn;
use rcl_rt::host::posix::Posix;
use rcl_rt::host::ssh::{Driver, Settings, Verify};
use rcl_rt::host::{ExecRequest, Exit, Machine, Removal, Source, WriteRequest};
use zeroize::Zeroizing;

const SIZE: u64 = 1 << 30;

const LIMIT: u64 = 64 << 20;

static ALONE: Mutex<()> = Mutex::new(());

/// The most memory that the program had resident at once, in bytes.
fn highest() -> u64 {
    // SAFETY: an all-zero `rusage` is a valid value, and getrusage fills it.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: the pointer is valid for the call.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    assert_eq!(rc, 0);
    let unit = if cfg!(target_vendor = "apple") {
        1
    } else {
        1024
    };
    u64::try_from(usage.ru_maxrss).unwrap() * unit
}

/// Runs `work` alone, and checks how far the highest value is above the one
/// of the program before its first test. No test before this one hides a
/// growth: each of them has the same limit.
fn within_the_limit(work: impl FnOnce()) {
    static START: OnceLock<u64> = OnceLock::new();
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let start = *START.get_or_init(highest);
    work();
    let grown = highest() - start;
    eprintln!("{} MiB more memory", grown >> 20);
    assert!(grown < LIMIT, "{grown} bytes more memory");
}

/// A file that is removed at the end of a test.
struct Temporary(PathBuf);

impl Temporary {
    fn new(name: &str) -> Temporary {
        Temporary(std::env::temp_dir().join(format!("rcl-memory-{name}-{}", std::process::id())))
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn write(machine: &dyn Machine, path: &str, content: Source<'_>) {
    let clock = SystemClock::new();
    let request = WriteRequest {
        path: path.to_owned(),
        ..WriteRequest::default()
    };
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    let written = machine.write_from(&request, content, &watch).unwrap();
    assert!(written.changed);
}

/// The content of the file at `path` on `from`, as a source for another
/// machine.
fn opened(from: &dyn Machine, path: &str) -> Source<'static> {
    let (size, reader) = from.open(path).unwrap();
    assert_eq!(size, SIZE);
    Source::Reader(reader)
}

/// A shell on this machine, reached as `sudo` reaches it.
fn shell(name: &str) -> Posix {
    Posix::new(name, Arc::new(Spawn::new()))
}

#[test]
fn a_gibibyte_between_two_machines() {
    let (from, to) = (Temporary::new("from"), Temporary::new("to"));
    // A file of zeros takes no room on most file systems.
    fs::File::create(&from.0).unwrap().set_len(SIZE).unwrap();
    within_the_limit(|| {
        let source = opened(&shell("a"), from.path());
        write(&shell("b"), to.path(), source);
    });
    assert_eq!(fs::metadata(&to.0).unwrap().len(), SIZE);
}

/// The input of a process that reads slowly holds up its source.
#[test]
fn a_gibibyte_into_a_program() {
    let from = Temporary::new("input");
    fs::File::create(&from.0).unwrap().set_len(SIZE).unwrap();
    within_the_limit(|| {
        for machine in [&shell("b") as &dyn Machine, &Local] {
            let clock = SystemClock::new();
            let request = ExecRequest {
                cmd: ["sh", "-c", "sleep 1; wc -c"].map(str::to_owned).to_vec(),
                ..ExecRequest::default()
            };
            let watch = Watch {
                clock: &clock,
                deadline: None,
            };
            let source = opened(&shell("a"), from.path());
            let result = machine
                .exec_from(&request, source, &watch, &mut |_, _| {})
                .unwrap();
            assert_eq!(result.exit, Exit::Code(0));
            let counted = String::from_utf8(result.stdout).unwrap();
            assert_eq!(counted.trim(), SIZE.to_string());
        }
    });
}

/// The way of a download to a machine behind SSH, and back.
#[test]
fn real_a_gibibyte_through_ssh_and_back() {
    let Ok(port) = std::env::var("RCL_TEST_SSH_PORT") else {
        eprintln!("skipped: RCL_TEST_SSH_PORT is not set");
        return;
    };
    let host = std::env::var("RCL_TEST_SSH_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let keys = PathBuf::from(std::env::var("RCL_TEST_SSH_KEYS").expect("RCL_TEST_SSH_KEYS"));
    let known = Temporary::new("known");
    let mut settings = Settings::new(&host, "rcl", known.0.clone());
    settings.port = port.parse().unwrap();
    settings.identity = Some(Zeroizing::new(fs::read(keys.join("id_ed25519")).unwrap()));
    settings.verify = Verify::New;
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    let connection = Driver::new().open_once(&settings, None, &watch).unwrap();
    let ssh = Posix::new("ssh", Arc::new(connection));
    let (from, to) = (Temporary::new("ssh-from"), Temporary::new("ssh-to"));
    fs::File::create(&from.0).unwrap().set_len(SIZE).unwrap();
    let there = format!("/tmp/rcl-memory-{}", std::process::id());
    within_the_limit(|| {
        write(&ssh, &there, opened(&Local, from.path()));
        write(&Local, to.path(), opened(&ssh, &there));
    });
    ssh.remove(&there, Removal::File).unwrap();
    assert_eq!(fs::metadata(&to.0).unwrap().len(), SIZE);
}

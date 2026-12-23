//! The memory of a copy does not grow with the file (network.md, section
//! 10.4, rule 5): 1 GiB goes from one machine to another in less than 64 MiB
//! of memory of the program.
//!
//! The tests are alone in this file, because the system counts the memory of
//! the whole program, and they run one after the other. The `real_` test
//! needs a server of SSH, as those of `ssh.rs` do.

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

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

/// The memory that the program has resident now, in bytes.
///
/// `getrusage` gives the highest value of a program, but on Linux that one
/// starts with the value of the program that started it, such as `cargo`,
/// and hides a growth below it. So the tests look again and again.
fn resident() -> u64 {
    if cfg!(target_os = "linux") {
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
        let kib = line.split_whitespace().nth(1).unwrap();
        return kib.parse::<u64>().unwrap() * 1024;
    }
    let pid = std::process::id().to_string();
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .unwrap();
    let kib = String::from_utf8(out.stdout).unwrap();
    kib.trim().parse::<u64>().unwrap() * 1024
}

/// Runs `work` alone. Gives how far the resident memory rose above its
/// value at the start, how often it was looked at, and the time. `work` gets
/// the number of the looks so far.
fn growth(work: impl FnOnce(&AtomicU32)) -> (u64, u32, Duration) {
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let start = resident();
    let began = Instant::now();
    let done = AtomicBool::new(false);
    let looks = AtomicU32::new(0);
    let highest = thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            let mut highest = start;
            while !done.load(Ordering::SeqCst) {
                highest = highest.max(resident());
                looks.fetch_add(1, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(20));
            }
            highest
        });
        // Also after a panic, or the scope would wait for ever.
        let result = catch_unwind(AssertUnwindSafe(|| work(&looks)));
        done.store(true, Ordering::SeqCst);
        let seen = watcher.join().unwrap();
        if let Err(panic) = result {
            resume_unwind(panic);
        }
        seen
    });
    (highest - start, looks.into_inner(), began.elapsed())
}

fn within_the_limit(work: impl FnOnce()) {
    let (grown, looks, took) = growth(|_| work());
    println!(
        "{} KiB more memory in {looks} looks, {:.1} s",
        grown >> 10,
        took.as_secs_f64()
    );
    assert!(looks >= 10, "the memory was looked at {looks} times");
    assert!(grown < LIMIT, "{grown} bytes more memory");
}

/// The other tests mean something only if this one passes.
#[test]
fn the_measure_sees_memory_that_grows() {
    let (grown, ..) = growth(|looks| {
        let block = vec![1_u8; usize::try_from(LIMIT).unwrap() + (8 << 20)];
        // One look can have started before the block was there.
        let before = looks.load(Ordering::SeqCst);
        while looks.load(Ordering::SeqCst) < before + 2 {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(std::hint::black_box(&block)[block.len() - 1], 1);
    });
    assert!(grown >= LIMIT, "only {grown} bytes more memory were seen");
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

fn endless(clock: &SystemClock) -> Watch<'_> {
    Watch {
        clock,
        deadline: None,
    }
}

fn write(machine: &dyn Machine, path: &str, content: Source<'_>) {
    let clock = SystemClock::new();
    let request = WriteRequest {
        path: path.to_owned(),
        ..WriteRequest::default()
    };
    let written = machine
        .write_from(&request, content, &endless(&clock))
        .unwrap();
    assert!(written.changed);
}

/// The content of the file at `path` on `from`, as a source for another
/// machine.
fn opened(from: &dyn Machine, path: &str) -> Source<'static> {
    let (size, reader) = from.open(path, &endless(&SystemClock::new())).unwrap();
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
    let watch = endless(&clock);
    let connection = Driver::new().open_once(&settings, None, &watch).unwrap();
    let ssh = Posix::new("ssh", Arc::new(connection));
    let (from, to) = (Temporary::new("ssh-from"), Temporary::new("ssh-to"));
    fs::File::create(&from.0).unwrap().set_len(SIZE).unwrap();
    let there = format!("/tmp/rcl-memory-{}", std::process::id());
    within_the_limit(|| write(&ssh, &there, opened(&Local, from.path())));
    within_the_limit(|| write(&Local, to.path(), opened(&ssh, &there)));
    ssh.remove(&there, Removal::File, &watch).unwrap();
    assert_eq!(fs::metadata(&to.0).unwrap().len(), SIZE);
}

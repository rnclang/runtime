//! Calls on files of the machine `local` whose file system stopped
//! answering (design/runtime.md, section 4.2; rnclang/runtime#234).
//!
//! One test stands in for such a file system with a [`System`] that waits
//! at a step. The other one mounts a real one, which only root can do. See
//! docs/testing.md, section "A file system that hangs".

use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rcl_rt::Code;
use rcl_rt::clock::{Clock, SystemClock, Watch};
use rcl_rt::host::local::{Local, Step, System, Traced};
use rcl_rt::host::{
    CreateRequest, DirectoryRequest, ExecRequest, Failure, Machine, Progress, Removal, Source,
    WriteRequest,
};

/// The time after which a call that ended counts as one that hung.
const LONG: Duration = Duration::from_secs(20);

/// How a call gets its end.
#[derive(Clone, Copy, Debug)]
enum Stop {
    Deadline,
    Cancellation,
}

const STOPS: [(Stop, Code); 2] = [
    (Stop::Deadline, Code::TIMEOUT),
    (Stop::Cancellation, Code::CANCELED),
];

/// The deadline of a call that hangs at once.
const SOON: Duration = Duration::from_millis(300);

/// Makes `call` with limits that pass after `deadline`, or after `hangs` says
/// that the call hangs.
fn stopped<T>(
    stop: Stop,
    deadline: Duration,
    hangs: Option<Receiver<()>>,
    call: impl FnOnce(&Watch<'_>) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let clock = SystemClock::new();
    let canceler = clock.canceler();
    let watch = Watch {
        clock: &clock,
        deadline: matches!(stop, Stop::Deadline)
            .then(|| clock.elapsed() + deadline.as_nanos() as i64),
    };
    let start = Instant::now();
    let result = std::thread::scope(|scope| {
        if matches!(stop, Stop::Cancellation) {
            scope.spawn(move || {
                match hangs {
                    Some(hangs) => hangs.recv_timeout(LONG).unwrap(),
                    None => std::thread::sleep(Duration::from_millis(200)),
                }
                canceler.request();
            });
        }
        call(&watch)
    });
    assert!(start.elapsed() < LONG, "{:?}", start.elapsed());
    result
}

/// The failure of a call that the engine stopped waiting for.
fn assert_given_up(failure: &Failure, code: Code, path: &str, name: &str) {
    assert_eq!(failure.code, code, "{name}: {failure}");
    let text = failure.to_string();
    assert!(text.contains(path), "{name}: {text}");
    assert!(text.contains("still in the kernel"), "{name}: {text}");
}

/// A system on which the step `at` waits until the test lets it go on.
struct Hanging {
    at: Step,
    hung: AtomicBool,
    reached: Sender<()>,
    release: Mutex<Receiver<()>>,
}

impl System for Hanging {
    fn before(&self, step: Step, _: &Path) -> io::Result<()> {
        if step == self.at {
            self.hung.store(true, Ordering::SeqCst);
            let _ = self.reached.send(());
            let _ = self.release.lock().unwrap().recv();
        }
        Ok(())
    }

    fn selinux(&self) -> bool {
        false
    }

    fn label(&self, _: &Path) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    fn set_label(&self, _: &fs::File, _: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn restorecon(&self, _: &Path) -> io::Result<()> {
        Ok(())
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rcl-hanging-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    dir
}

/// Lets a write hang at `at` and gives it up. Then lets the write go on. A
/// busy machine can need the whole deadline for the steps before, so then
/// there is more time.
fn hang_at(at: Step, stop: Stop, code: Code) {
    let done = [SOON, SOON * 10, SOON * 40]
        .into_iter()
        .any(|deadline| hung_at(at, stop, deadline, code));
    assert!(done, "{at:?} {stop:?}: the write did not get to the step");
}

/// False if the deadline passed before the step.
fn hung_at(at: Step, stop: Stop, deadline: Duration, code: Code) -> bool {
    let name = format!("{at:?} {stop:?}");
    let dir = scratch(&format!("{at:?}-{stop:?}"));
    let file = dir.join("file");
    let path = file.to_str().unwrap().to_owned();
    if at != Step::Link {
        fs::write(&file, "old").unwrap();
    }
    let (reached, hangs) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let system = Arc::new(Hanging {
        at,
        hung: AtomicBool::new(false),
        reached,
        release: Mutex::new(released),
    });
    let machine = Traced(system.clone());
    let failure = stopped(stop, deadline, Some(hangs), |watch| {
        if at == Step::Link {
            let request = CreateRequest {
                path: path.clone(),
                content: b"new".to_vec(),
                mode: 0o600,
                ..CreateRequest::default()
            };
            return machine.create(&request, watch).map(|_| ());
        }
        let request = WriteRequest {
            path: path.clone(),
            content: Some(b"new".to_vec()),
            validate: Some(vec!["true".to_owned()]),
            // The copy is a write of its own, with the same steps.
            backup: (at == Step::Backup).then(|| dir.join("copy").to_str().unwrap().to_owned()),
            ..WriteRequest::default()
        };
        machine.write(&request, watch).map(|_| ())
    })
    .unwrap_err();
    let hung = system.hung.load(Ordering::SeqCst);
    if hung {
        assert_given_up(&failure, code, &path, &name);
        assert_eq!(
            (failure.progress, failure.untouched),
            (Progress::Unknown, false),
            "{name}: the call can still finish"
        );
    } else {
        assert_eq!(failure.code, code, "{name}: {failure}");
    }

    // The file system answers again. The call that hung ends, and nothing
    // comes after it.
    drop((machine, release));
    let start = Instant::now();
    while Arc::strong_count(&system) > 1 {
        assert!(start.elapsed() < LONG, "{name}: the call goes on");
        std::thread::sleep(Duration::from_millis(5));
    }
    if !hung {
        fs::remove_dir_all(&dir).unwrap();
        return false;
    }
    let content = fs::read_to_string(&file).ok();
    let want = match at {
        Step::Rename | Step::FlushDirectory | Step::Link => "new",
        _ => "old",
    };
    assert_eq!(content.as_deref(), Some(want), "{name}");
    let entries = fs::read_dir(&dir).unwrap().count();
    assert_eq!(entries, 1, "{name}: a new file or a copy is there");
    fs::remove_dir_all(&dir).unwrap();
    true
}

/// Runs the rows at the same time: each one waits for a second.
fn all(rows: Vec<Box<dyn FnOnce() + Send>>) {
    let threads: Vec<_> = rows.into_iter().map(std::thread::spawn).collect();
    let ended: Vec<_> = threads.into_iter().map(|t| t.join()).collect();
    assert!(ended.iter().all(Result::is_ok), "a row failed");
}

#[test]
fn a_write_that_hangs_is_given_up_and_takes_no_further_step() {
    let mut rows: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
    for at in [
        Step::Content,
        Step::Owner,
        Step::Mode,
        Step::Validate,
        Step::FlushFile,
        Step::Backup,
        Step::Rename,
        Step::FlushDirectory,
        Step::Link,
    ] {
        for (stop, code) in STOPS {
            rows.push(Box::new(move || hang_at(at, stop, code)));
        }
    }
    all(rows);
}

/// A call that is only slow says how far it got: the machine waits for the
/// step that runs, and the next one does not start. Nothing changed for
/// certain if the new file is gone and no copy of the old one is there.
#[test]
fn a_slow_step_ends_with_the_target_as_it_was() {
    // The slow step, what happens to the new file meanwhile, the entries
    // that are left next to the target, and whether nothing changed.
    let rows: [(&str, Step, bool, bool, usize, bool); 3] = [
        ("before the flush", Step::FlushFile, false, false, 0, true),
        (
            "a new file that stays",
            Step::FlushFile,
            true,
            false,
            1,
            false,
        ),
        // The first directory that is flushed is that of the copy.
        (
            "after the copy",
            Step::FlushDirectory,
            false,
            true,
            1,
            false,
        ),
    ];
    for (name, at, blocked, backup, left, untouched) in rows {
        let dir = scratch(&format!("slow-{at:?}-{blocked}"));
        let file = dir.join("file");
        fs::write(&file, "old").unwrap();
        let (reached, hangs) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let machine = Traced(Arc::new(Hanging {
            at,
            hung: AtomicBool::new(false),
            reached,
            release: Mutex::new(released),
        }));
        let request = WriteRequest {
            path: file.to_str().unwrap().to_owned(),
            content: Some(b"new".to_vec()),
            backup: backup.then(|| dir.join("copy").to_str().unwrap().to_owned()),
            ..WriteRequest::default()
        };
        let clock = SystemClock::new();
        let failure = std::thread::scope(|scope| {
            let canceler = clock.canceler();
            let (dir, file) = (&dir, &file);
            scope.spawn(move || {
                hangs.recv_timeout(LONG).unwrap();
                if blocked {
                    // A directory in its place, which no user can remove
                    // like a file.
                    let new = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
                    let new = new.filter(|path| path != file).last().unwrap();
                    fs::remove_file(&new).unwrap();
                    fs::create_dir(&new).unwrap();
                }
                canceler.request();
                // Less than the machine waits for a call that has to end.
                std::thread::sleep(Duration::from_millis(100));
                drop(release);
            });
            let watch = Watch {
                clock: &clock,
                deadline: None,
            };
            machine.write(&request, &watch).unwrap_err()
        });
        assert_eq!(
            (failure.code, failure.progress, failure.untouched),
            (Code::CANCELED, Progress::Unknown, untouched),
            "{name}: {failure}"
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), "old", "{name}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1 + left, "{name}");
        fs::remove_dir_all(&dir).unwrap();
    }
}

/// Mounts a file system at `$1` whose server never answers a request, and
/// takes it away when the standard input ends: the server is this shell,
/// which holds the connection open and reads nothing from it.
const MOUNT: &str = r#"
exec 3<>/dev/fuse
mount -i -t fuse -o fd=3,rootmode=40000,user_id=0,group_id=0,allow_other hangs "$1"
echo ready
cat >/dev/null
exec 3>&-
umount -l "$1"
"#;

#[test]
fn every_call_on_a_file_system_that_hangs_ends_at_its_limits() {
    if std::env::var_os("RCL_TEST_HANGING_FS").is_none_or(|v| v.is_empty()) {
        eprintln!("skipped: RCL_TEST_HANGING_FS is not set");
        return;
    }
    let dir = scratch("mount");
    let mut server = Command::new("sudo")
        .args(["-n", "sh", "-euc", MOUNT, "sh"])
        .arg(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(server.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "ready\n", "the file system is not there");

    type Call = fn(&str, &Watch<'_>) -> Result<(), Failure>;
    let calls: [(&str, Call); 14] = [
        ("stat", |path, watch| Local.stat(path, watch).map(|_| ())),
        ("list", |path, watch| Local.list(path, watch).map(|_| ())),
        ("open", |path, watch| Local.open(path, watch).map(|_| ())),
        ("read", |path, watch| {
            let mut content = Vec::new();
            let mut file = Local.read(path, watch)?;
            let read = file.read_to_end(&mut content);
            read.map(|_| ()).map_err(|e| Failure::from_io(e).unwrap())
        }),
        ("write", |path, watch| {
            let request = WriteRequest {
                path: path.to_owned(),
                content: Some(b"new".to_vec()),
                ..WriteRequest::default()
            };
            Local.write(&request, watch).map(|_| ())
        }),
        ("write_from", |path, watch| {
            let request = WriteRequest {
                path: path.to_owned(),
                ..WriteRequest::default()
            };
            let content = Source::Reader(Box::new(&b"new"[..]));
            Local.write_from(&request, content, watch).map(|_| ())
        }),
        ("directory", |path, watch| {
            let request = DirectoryRequest {
                path: path.to_owned(),
                ..DirectoryRequest::default()
            };
            Local.directory(&request, watch).map(|_| ())
        }),
        ("remove a file", |path, watch| {
            Local.remove(path, Removal::File, watch).map(|_| ())
        }),
        ("remove a directory", |path, watch| {
            Local.remove(path, Removal::Directory, watch).map(|_| ())
        }),
        ("link", |path, watch| {
            Local.link(path, "to", watch).map(|_| ())
        }),
        ("create", |path, watch| {
            let request = CreateRequest {
                path: path.to_owned(),
                content: b"new".to_vec(),
                mode: 0o600,
                ..CreateRequest::default()
            };
            Local.create(&request, watch).map(|_| ())
        }),
        ("a program", |path, watch| {
            let request = ExecRequest {
                cmd: vec![path.to_owned()],
                ..ExecRequest::default()
            };
            Local.exec(&request, watch, &mut |_, _| {}).map(|_| ())
        }),
        ("a working directory", |path, watch| {
            let request = ExecRequest {
                cmd: vec!["true".to_owned()],
                workdir: Some(path.to_owned()),
                ..ExecRequest::default()
            };
            Local.exec(&request, watch, &mut |_, _| {}).map(|_| ())
        }),
        ("the input of a program", |path, watch| {
            let request = ExecRequest {
                cmd: vec!["cat".to_owned()],
                ..ExecRequest::default()
            };
            let input = Source::File(path.to_owned());
            Local
                .exec_from(&request, input, watch, &mut |_, _| {})
                .map(|_| ())
        }),
    ];
    let mut rows: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
    for (name, call) in calls {
        for (stop, code) in STOPS {
            let path = dir.join("entry").to_str().unwrap().to_owned();
            rows.push(Box::new(move || {
                let failure = stopped(stop, SOON, None, |watch| call(&path, watch)).unwrap_err();
                assert_given_up(&failure, code, &path, &format!("{name} {stop:?}"));
                // A process whose input is not there did not start.
                let progress = match name {
                    "the input of a program" => Progress::NotStarted,
                    _ => Progress::Unknown,
                };
                assert_eq!(failure.progress, progress, "{name}: {failure}");
            }));
        }
    }
    all(rows);
    drop(server.stdin.take());
    assert!(server.wait().unwrap().success());
    fs::remove_dir(&dir).unwrap();
}

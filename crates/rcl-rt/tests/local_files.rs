//! The steps of a write of the machine `local` (design/runtime.md, section
//! 6), and what a test cannot ask of every machine, such as the mask of the
//! process. The rules of operations.md, chapter 4, are in `tests/matrix`.

use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rcl_rt::Code;
use rcl_rt::clock::{Clock, ManualClock, SystemClock, Watch};
use rcl_rt::host::local::{Local, Os, Step, System, Traced};
use rcl_rt::host::{DirectoryRequest, Failure, Machine, Progress, WriteRequest, Written};

/// A directory of its own for a test, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        Scratch::inside(&std::env::temp_dir(), name)
    }

    fn inside(parent: &Path, name: &str) -> Scratch {
        let dir = parent.join(format!("rcl-files-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        Scratch(dir)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }

    fn put(&self, name: &str, content: &str, mode: u32) -> String {
        let path = self.path(name);
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    /// Entries that a write left behind.
    fn leftovers(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with('.') && n.contains(".rcl"))
            .collect();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // A test can leave a directory that may not be read.
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn root() -> bool {
    // SAFETY: geteuid has no arguments and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

fn mode(path: &str) -> u32 {
    fs::metadata(path).unwrap().mode() & 0o7777
}

fn write_on(machine: &dyn Machine, request: &WriteRequest) -> Result<Written, Failure> {
    let clock = SystemClock::new();
    machine.write(
        request,
        &Watch {
            clock: &clock,
            deadline: None,
        },
    )
}

fn write(request: &WriteRequest) -> Result<Written, Failure> {
    write_on(&Local, request)
}

fn content(path: &str, text: &str) -> WriteRequest {
    WriteRequest {
        path: path.to_owned(),
        content: Some(text.as_bytes().to_vec()),
        ..WriteRequest::default()
    }
}

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn a_new_entry_gets_its_mode_whatever_the_mask_is() {
    let s = Scratch::new("new");
    // SAFETY: umask only sets the mask of the process and gives the old one.
    let old = unsafe { libc::umask(0o077) };
    let rows = [
        ("plain", false, None, 0o644),
        ("sensitive", true, None, 0o600),
        ("with a mode", false, Some(0o640), 0o640),
    ];
    let clock = SystemClock::new();
    let made = Local.directory(
        &DirectoryRequest {
            path: s.path("a/dir"),
            ..DirectoryRequest::default()
        },
        &Watch {
            clock: &clock,
            deadline: None,
        },
    );
    let mut results = Vec::new();
    for (name, sensitive, bits, _) in rows {
        let path = s.path(name);
        let written = write(&WriteRequest {
            sensitive,
            mode: bits,
            ..content(&path, "text")
        });
        results.push((path, written));
    }
    // SAFETY: as above.
    unsafe { libc::umask(old) };
    assert!(made.unwrap());
    assert_eq!(mode(&s.path("a/dir")), 0o755, "a directory");
    for ((name, _, _, want), (path, written)) in rows.iter().zip(results) {
        assert!(written.unwrap().changed, "{name}");
        assert_eq!(mode(&path), *want, "{name}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "text", "{name}");
    }
}

/// A system that records the steps of a write with the mode and the group
/// of the new file at each one, can fail one step, and stands in for
/// SELinux.
#[derive(Default)]
struct Recorder {
    fail: Option<(Step, i32)>,
    /// Whether the copy for `backup` cannot get its owner and its group.
    copy_without_owner: bool,
    selinux: bool,
    label: Option<Vec<u8>>,
    label_fails: bool,
    restorecon_fails: bool,
    log: Mutex<Vec<String>>,
    seen: Mutex<Vec<(Step, u32, u32)>>,
}

impl Recorder {
    fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl System for Recorder {
    fn before(&self, step: Step, path: &Path) -> io::Result<()> {
        let copying = self.log().iter().any(|line| line == "Backup");
        self.log.lock().unwrap().push(format!("{step:?}"));
        if let Ok(m) = fs::symlink_metadata(path) {
            self.seen
                .lock()
                .unwrap()
                .push((step, m.mode() & 0o7777, m.gid()));
        }
        match self.fail {
            Some((at, errno)) if at == step => Err(io::Error::from_raw_os_error(errno)),
            _ if copying && self.copy_without_owner && step == Step::Owner => {
                Err(io::Error::from_raw_os_error(libc::EPERM))
            }
            _ => Ok(()),
        }
    }

    fn selinux(&self) -> bool {
        self.selinux
    }

    fn label(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        self.log.lock().unwrap().push(format!(
            "label of {}",
            path.file_name().unwrap().to_string_lossy()
        ));
        Ok(self.label.clone())
    }

    fn set_label(&self, _: &fs::File, label: &[u8]) -> io::Result<()> {
        self.log
            .lock()
            .unwrap()
            .push(format!("set label {}", String::from_utf8_lossy(label)));
        if self.label_fails {
            return Err(io::Error::from_raw_os_error(libc::ENOTSUP));
        }
        Ok(())
    }

    fn restorecon(&self, path: &Path) -> io::Result<()> {
        self.log.lock().unwrap().push(format!(
            "restorecon {}",
            path.file_name().unwrap().to_string_lossy()
        ));
        if self.restorecon_fails {
            return Err(io::Error::other("restorecon ended with exit status: 1"));
        }
        Ok(())
    }
}

#[test]
fn a_failed_step_leaves_the_target_and_no_new_file() {
    let s = Scratch::new("steps");
    let file = s.put("file", "old", 0o644);
    let rows = [
        (Step::Create, libc::ENOSPC, Code::FILE_ERROR),
        (Step::Content, libc::ENOSPC, Code::FILE_ERROR),
        (Step::Owner, libc::EPERM, Code::PERMISSION_DENIED),
        (Step::Mode, libc::EPERM, Code::PERMISSION_DENIED),
        (Step::FlushFile, libc::EIO, Code::FILE_ERROR),
        (Step::Rename, libc::EXDEV, Code::FILE_ERROR),
    ];
    for (step, errno, want) in rows {
        let recorder = Recorder {
            fail: Some((step, errno)),
            ..Recorder::default()
        };
        let failure = write_on(&Traced(&recorder), &content(&file, "new")).unwrap_err();
        assert_eq!(failure.code, want, "{step:?}: {failure}");
        assert!(!failure.changed, "{step:?}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "old", "{step:?}");
        assert_eq!(s.leftovers(), Vec::<String>::new(), "{step:?}");
    }
}

#[test]
fn after_the_rename_a_problem_is_a_warning() {
    let s = Scratch::new("after");
    let file = s.put("file", "old", 0o644);
    let rows = [
        ("a flush of the directory that fails", libc::EIO, 1),
        (
            "a file system that cannot flush a directory",
            libc::EINVAL,
            0,
        ),
    ];
    for (name, errno, warnings) in rows {
        let recorder = Recorder {
            fail: Some((Step::FlushDirectory, errno)),
            ..Recorder::default()
        };
        let text = format!("new {errno}");
        let written = write_on(&Traced(&recorder), &content(&file, &text)).unwrap();
        assert!(written.changed, "{name}");
        assert_eq!(
            written.warnings.len(),
            warnings,
            "{name}: {:?}",
            written.warnings
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), text, "{name}");
        assert_eq!(s.leftovers(), Vec::<String>::new(), "{name}");
    }
}

#[test]
fn the_steps_of_a_write_in_their_order() {
    let s = Scratch::new("order");
    let file = s.put("file", "old", 0o644);
    let recorder = Recorder::default();
    let request = WriteRequest {
        validate: Some(strs(&["true"])),
        ..content(&file, "new")
    };
    write_on(&Traced(&recorder), &request).unwrap();
    assert_eq!(
        recorder.log(),
        strs(&[
            "Create",
            "Content",
            "Owner",
            "Mode",
            "Validate",
            "FlushFile",
            "Rename",
            "FlushDirectory"
        ])
    );
}

#[test]
fn the_label_of_the_old_file_goes_to_the_new_one() {
    let s = Scratch::new("label");
    let old = s.put("old", "old", 0o644);
    let label = b"system_u:object_r:etc_t:s0".to_vec();
    let rows = [
        (
            "a file that replaces another gets its label",
            old.clone(),
            Recorder {
                selinux: true,
                label: Some(label.clone()),
                ..Recorder::default()
            },
            vec![
                "Create",
                "Content",
                "Owner",
                "Mode",
                "Label",
                "label of old",
                "set label system_u:object_r:etc_t:s0",
                "FlushFile",
                "Rename",
                "FlushDirectory",
            ],
            Ok(0),
        ),
        (
            "a new path gets the label of the policy after the rename",
            s.path("new"),
            Recorder {
                selinux: true,
                ..Recorder::default()
            },
            vec![
                "Create",
                "Content",
                "Owner",
                "Mode",
                "FlushFile",
                "Rename",
                "Restorecon",
                "restorecon new",
                "FlushDirectory",
            ],
            Ok(0),
        ),
        (
            "a restorecon that fails is a warning",
            s.path("other"),
            Recorder {
                selinux: true,
                restorecon_fails: true,
                ..Recorder::default()
            },
            vec![
                "Create",
                "Content",
                "Owner",
                "Mode",
                "FlushFile",
                "Rename",
                "Restorecon",
                "restorecon other",
                "FlushDirectory",
            ],
            Ok(1),
        ),
        (
            "a label that cannot be given fails before the rename",
            old.clone(),
            Recorder {
                selinux: true,
                label: Some(label.clone()),
                label_fails: true,
                ..Recorder::default()
            },
            vec![
                "Create",
                "Content",
                "Owner",
                "Mode",
                "Label",
                "label of old",
                "set label system_u:object_r:etc_t:s0",
            ],
            Err(Code::FILE_ERROR),
        ),
        (
            "without SELinux there is no label step",
            old.clone(),
            Recorder {
                label: Some(label.clone()),
                ..Recorder::default()
            },
            vec![
                "Create",
                "Content",
                "Owner",
                "Mode",
                "FlushFile",
                "Rename",
                "FlushDirectory",
            ],
            Ok(0),
        ),
    ];
    for (n, (name, path, recorder, log, want)) in rows.into_iter().enumerate() {
        s.put("old", "old", 0o644);
        let result = write_on(&Traced(&recorder), &content(&path, &format!("content {n}")));
        assert_eq!(recorder.log(), log, "{name}");
        match (result, want) {
            (Ok(written), Ok(warnings)) => {
                assert!(written.changed, "{name}");
                assert_eq!(
                    written.warnings.len(),
                    warnings,
                    "{name}: {:?}",
                    written.warnings
                );
            }
            (Err(f), Err(code)) => {
                assert_eq!(f.code, code, "{name}: {f}");
                assert_eq!(fs::read_to_string(&old).unwrap(), "old", "{name}");
            }
            (got, _) => panic!("{name}: {got:?}"),
        }
        assert_eq!(s.leftovers(), Vec::<String>::new(), "{name}");
    }
}

/// A read and a list look at the limits of the call before each piece and
/// each entry.
#[test]
fn a_read_and_a_list_end_at_the_limits() {
    let s = Scratch::new("limits");
    let file = s.put("file", "content", 0o644);
    let dir = s.path("");
    let clock = ManualClock::new(SystemClock::new().now()).canceling_at(2);
    for (deadline, code) in [(Some(1), Code::TIMEOUT), (None, Code::CANCELED)] {
        let watch = Watch {
            clock: &clock,
            deadline,
        };
        let mut content = Vec::new();
        let mut reader = Local.read(&file, &watch).unwrap();
        clock.advance(1);
        let error = reader.read_to_end(&mut content).unwrap_err();
        let read = Failure::from_io(error).unwrap();
        let list = Local.list(&dir, &watch).unwrap_err();
        for failure in [read, list] {
            assert_eq!(
                (failure.code, failure.progress),
                (code, Progress::Unknown),
                "{failure}"
            );
        }
        assert_eq!(content, b"");
    }
}

/// The group of the process and another group that it belongs to.
fn two_groups() -> (u32, u32) {
    // SAFETY: getegid has no arguments and cannot fail.
    let own = unsafe { libc::getegid() };
    let mut groups = vec![0 as libc::gid_t; 256];
    let n = i32::try_from(groups.len()).unwrap();
    // SAFETY: `groups` has room for `n` entries.
    let n = unsafe { libc::getgroups(n, groups.as_mut_ptr()) };
    groups.truncate(usize::try_from(n).unwrap());
    let other = groups
        .into_iter()
        .find(|g| *g != own)
        .expect("the user of the test belongs to a second group");
    (own, other)
}

#[test]
fn the_new_file_is_private_until_it_has_its_group() {
    let s = Scratch::new("setgid");
    let (own, other) = two_groups();
    let dir = s.path("shared");
    fs::create_dir(&dir).unwrap();
    std::os::unix::fs::chown(&dir, None, Some(other)).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o2775)).unwrap();
    let file = format!("{dir}/app.conf");
    let recorder = Recorder::default();
    let request = WriteRequest {
        group: Some(own.to_string()),
        mode: Some(0o640),
        ..content(&file, "password = x\n")
    };
    assert!(write_on(&Traced(&recorder), &request).unwrap().changed);
    let seen = recorder.seen.lock().unwrap().clone();
    let content_step = seen.iter().find(|(s, _, _)| *s == Step::Content).unwrap();
    assert_eq!(
        content_step.2, other,
        "the new file starts with the group of the directory"
    );
    for (step, bits, gid) in &seen {
        if matches!(step, Step::Content | Step::Owner) {
            assert_eq!(bits & 0o077, 0, "{step:?}: group {gid}, mode {bits:o}");
        }
        if *step == Step::Mode {
            assert_eq!(*gid, own, "the group comes before the mode");
            assert_eq!(bits & 0o077, 0, "{step:?}: mode {bits:o}");
        }
    }
    let metadata = fs::metadata(&file).unwrap();
    assert_eq!((metadata.gid(), metadata.mode() & 0o7777), (own, 0o640));
}

/// The old content is as private in the copy as it was in the file, also
/// where a copy with another group and a wider mode is there already.
#[test]
fn backup_gives_the_copy_the_group_and_the_mode_of_the_old_file() {
    let s = Scratch::new("backup-group");
    let (own, other) = two_groups();
    let set = |path: &str, group: u32, mode: u32| {
        std::os::unix::fs::chown(path, None, Some(group)).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    for (name, there, refused, want) in [
        ("a new copy", false, false, 0o640),
        ("over a copy", true, false, 0o640),
        ("a new copy without the group", false, true, 0o600),
        ("over a copy, without the group", true, true, 0o600),
    ] {
        let file = s.put("app.conf", "password", 0o600);
        set(&file, other, 0o2640);
        let copy = s.path("app.conf.bak");
        let _ = fs::remove_file(&copy);
        if there {
            s.put("app.conf.bak", "older", 0o600);
            set(&copy, own, 0o666);
        }
        let recorder = Recorder {
            copy_without_owner: refused,
            ..Recorder::default()
        };
        let request = WriteRequest {
            backup: Some(copy.clone()),
            ..content(&file, "new")
        };
        assert!(write_on(&Traced(&recorder), &request).unwrap().changed);
        assert_eq!(fs::read_to_string(&copy).unwrap(), "password", "{name}");
        assert_eq!(mode(&copy), want, "{name}");
        if !refused {
            assert_eq!(fs::metadata(&copy).unwrap().gid(), other, "{name}");
        }
        // The file itself keeps what it had.
        let now = fs::metadata(&file).unwrap();
        assert_eq!((now.gid(), now.mode() & 0o7777), (other, 0o2640), "{name}");

        let seen = recorder.seen.lock().unwrap().clone();
        let start = seen
            .iter()
            .position(|(step, ..)| *step == Step::Backup)
            .unwrap();
        for (step, bits, gid) in &seen[start + 1..] {
            if matches!(step, Step::Content | Step::Owner | Step::Mode) {
                assert_eq!(*bits, 0o600, "{name}: {step:?}");
            }
            if *step == Step::Mode && !refused {
                assert_eq!(*gid, other, "{name}: the group comes before the mode");
            }
        }
    }
}

/// A user can give every file of their own the bit set-user-ID. The copy
/// that a session as root makes of it must not run as root.
#[test]
fn backup_of_a_program_of_another_user_stays_with_that_user() {
    if !root() {
        eprintln!("skipped: only root can make a file of another user");
        return;
    }
    let s = Scratch::new("backup-program");
    let copy = s.path("tool.bak");
    for name in ["a new copy", "over a copy that belongs to root"] {
        let file = s.put("tool", "a program of the user", 0o755);
        std::os::unix::fs::chown(&file, Some(1000), Some(1000)).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o6755)).unwrap();
        let request = WriteRequest {
            backup: Some(copy.clone()),
            ..content(&file, "new")
        };
        assert!(write(&request).unwrap().changed, "{name}");
        let made = fs::metadata(&copy).unwrap();
        assert_eq!(
            (made.uid(), made.gid(), made.mode() & 0o7777),
            (1000, 1000, 0o755),
            "{name}"
        );
        std::os::unix::fs::chown(&copy, Some(0), Some(0)).unwrap();
    }
}

/// The label step on a host with SELinux, before a release
/// (docs/testing.md). The directory is under the home directory, whose
/// files have a label in the policy; files under `/tmp` have none.
#[test]
#[ignore = "needs a host with SELinux in enforcing mode, chcon and matchpathcon"]
fn selinux_labels_on_a_host_that_has_it() {
    assert!(Os.selinux(), "the host has no SELinux");
    let home = std::env::var_os("HOME").expect("HOME is set");
    let s = Scratch::inside(Path::new(&home), "selinux");
    let label = |path: &str| {
        let bytes = Os.label(Path::new(path)).unwrap().expect("a label");
        String::from_utf8(bytes)
            .unwrap()
            .trim_end_matches('\0')
            .to_owned()
    };
    let file = s.put("file", "old", 0o644);
    let status = std::process::Command::new("chcon")
        .args(["-t", "httpd_sys_content_t", &file])
        .status()
        .unwrap();
    assert!(status.success(), "chcon");
    let before = label(&file);
    assert!(write(&content(&file, "new")).unwrap().changed);
    assert_eq!(
        label(&file),
        before,
        "a file that replaces another keeps its label"
    );

    let new = s.path("new");
    let written = write(&content(&new, "x")).unwrap();
    assert!(written.warnings.is_empty(), "{:?}", written.warnings);
    let policy = std::process::Command::new("matchpathcon")
        .args(["-n", &new])
        .output()
        .unwrap();
    let want = String::from_utf8(policy.stdout).unwrap();
    assert_eq!(
        label(&new),
        want.trim(),
        "a new path gets the label of the policy"
    );
}

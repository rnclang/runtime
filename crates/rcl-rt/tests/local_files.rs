//! The steps of a write of the machine `local` (design/runtime.md, section
//! 6), and what a test cannot ask of every machine, such as the mask of the
//! process. The rules of operations.md, chapter 4, are in `tests/matrix`.

use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rcl_rt::Code;
use rcl_rt::clock::{Clock, ManualClock, SystemClock, Watch};
use rcl_rt::host::local::{Local, Step, System, Traced};
use rcl_rt::host::{
    CreateRequest, Created, DirectoryRequest, Failure, Machine, Progress, WriteRequest, Written,
};

/// A directory of its own for a test, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("rcl-files-{name}-{}", std::process::id()));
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
    assert!(made.unwrap().changed);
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
    /// Whether the copy for `backup` cannot get its ACL.
    copy_without_acl: bool,
    selinux: bool,
    label: Option<Vec<u8>>,
    /// Whether a new file has this label from the start.
    one_label: bool,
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
            _ if copying && self.copy_without_acl && step == Step::Attributes => {
                Err(io::Error::from_raw_os_error(libc::EPERM))
            }
            _ => Ok(()),
        }
    }

    fn selinux(&self) -> bool {
        self.selinux
    }

    fn label(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        let name = path.file_name().unwrap().to_string_lossy();
        let new = name.starts_with('.');
        let name = if new { "the new file" } else { &*name };
        self.log.lock().unwrap().push(format!("label of {name}"));
        if new && !self.one_label {
            return Ok(Some(b"system_u:object_r:tmp_t:s0".to_vec()));
        }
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
        (Step::Attributes, libc::ENOSPC, Code::PERMISSION_DENIED),
        (Step::Owner, libc::EPERM, Code::PERMISSION_DENIED),
        (Step::Mode, libc::EPERM, Code::PERMISSION_DENIED),
        (Step::FlushFile, libc::EIO, Code::FILE_ERROR),
        (Step::Rename, libc::EXDEV, Code::FILE_ERROR),
    ];
    for (step, errno, want) in rows {
        let recorder = Arc::new(Recorder {
            fail: Some((step, errno)),
            ..Recorder::default()
        });
        let failure = write_on(&Traced(recorder.clone()), &content(&file, "new")).unwrap_err();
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
        let recorder = Arc::new(Recorder {
            fail: Some((Step::FlushDirectory, errno)),
            ..Recorder::default()
        });
        let text = format!("new {errno}");
        let written = write_on(&Traced(recorder.clone()), &content(&file, &text)).unwrap();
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
    let recorder = Arc::new(Recorder::default());
    let request = WriteRequest {
        validate: Some(strs(&["true"])),
        ..content(&file, "new")
    };
    write_on(&Traced(recorder.clone()), &request).unwrap();
    assert_eq!(
        recorder.log(),
        strs(&[
            "Create",
            "Content",
            "Attributes",
            "Owner",
            "Mode",
            "Validate",
            "FlushFile",
            "Rename",
            "FlushDirectory"
        ])
    );
}

/// ACLs and extended attributes as the system has them, without a program
/// that a machine may not have.
#[cfg(target_os = "linux")]
mod extended {
    use std::ffi::{CStr, CString};

    /// Entries with a tag, rights and an id. The user 1 may read, the group
    /// may not, and the mask is `r`.
    const ENTRIES: [(u16, u16, u32); 5] = [
        (0x01, 6, u32::MAX),
        (0x02, 4, 1),
        (0x04, 0, u32::MAX),
        (0x10, 4, u32::MAX),
        (0x20, 0, u32::MAX),
    ];

    fn set(path: &str, name: &CStr, value: &[u8]) {
        let path = CString::new(path).unwrap();
        // SAFETY: the names are C strings, and the value has its length.
        let rc = unsafe {
            libc::setxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
    }

    fn get(path: &str, name: &CStr) -> Option<Vec<u8>> {
        let path = CString::new(path).unwrap();
        let mut value = vec![0; 1024];
        // SAFETY: as in `set`.
        let len = unsafe {
            libc::getxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
            )
        };
        value.truncate(usize::try_from(len).ok()?);
        Some(value)
    }

    fn acl() -> Vec<u8> {
        let mut value = 2u32.to_le_bytes().to_vec();
        for (tag, rights, id) in ENTRIES {
            value.extend(tag.to_le_bytes());
            value.extend(rights.to_le_bytes());
            value.extend(id.to_le_bytes());
        }
        value
    }

    pub fn give_acl(path: &str) {
        set(path, c"system.posix_acl_access", &acl());
    }

    pub fn give_default_acl(dir: &str) {
        set(dir, c"system.posix_acl_default", &acl());
    }

    /// Whether the ACL names the user 1.
    pub fn has_acl(path: &str) -> bool {
        let entry = [2, 0, 4, 0, 1, 0, 0, 0];
        get(path, c"system.posix_acl_access").is_some_and(|acl| acl.windows(8).any(|w| w == entry))
    }

    pub fn give_attribute(path: &str, value: &str) {
        set(path, c"user.origin", value.as_bytes());
    }

    pub fn attribute(path: &str) -> Option<String> {
        get(path, c"user.origin").map(|v| String::from_utf8(v).unwrap())
    }
}

#[cfg(target_os = "macos")]
mod extended {
    use std::process::Command;

    fn run(program: &str, args: &[&str]) -> Option<String> {
        let done = Command::new(program).args(args).output().unwrap();
        let text = String::from_utf8(done.stdout).unwrap();
        done.status.success().then(|| text.trim_end().to_owned())
    }

    pub fn give_acl(path: &str) {
        run("chmod", &["+a", "daemon allow read", path]).unwrap();
    }

    pub fn give_default_acl(dir: &str) {
        run("chmod", &["+a", "daemon allow read,file_inherit", dir]).unwrap();
    }

    pub fn has_acl(path: &str) -> bool {
        run("ls", &["-le", path]).unwrap().contains("user:daemon ")
    }

    pub fn give_attribute(path: &str, value: &str) {
        run("xattr", &["-w", "user.origin", value, path]).unwrap();
    }

    pub fn attribute(path: &str) -> Option<String> {
        run("xattr", &["-p", "user.origin", path])
    }
}

#[test]
fn a_new_file_has_the_acl_and_the_attributes_of_the_old_one() {
    use extended::{attribute, give_acl, give_attribute, has_acl};

    let s = Scratch::new("acl");
    for (name, bits, want) in [
        ("as it was", None, 0o640),
        ("with another mode", Some(0o600), 0o600),
    ] {
        let file = s.put(name, "old", 0o640);
        give_acl(&file);
        give_attribute(&file, name);
        let backup = s.path("backup");
        let recorder = Arc::new(Recorder::default());
        let request = WriteRequest {
            mode: bits,
            backup: Some(backup.clone()),
            ..content(&file, "new")
        };
        write_on(&Traced(recorder.clone()), &request).unwrap();
        for (path, text, want) in [(&file, "new", want), (&backup, "old", 0o640)] {
            assert_eq!(fs::read_to_string(path).unwrap(), text, "{name}");
            assert!(has_acl(path), "{name}: the ACL of {path}");
            assert_eq!(attribute(path).as_deref(), Some(name), "{path}");
            assert_eq!(mode(path), want, "{name}: the mode of {path}");
        }
        // Nobody else can read a new file before it has its mode.
        let seen = recorder.seen.lock().unwrap();
        for (step, bits, _) in seen.iter().filter(|(step, ..)| *step == Step::Mode) {
            assert_eq!(*bits, 0o600, "{name}: at {step:?}");
        }
    }
}

#[test]
fn a_directory_gives_its_acl_only_to_a_file_that_replaces_nothing() {
    use extended::{give_default_acl, has_acl};

    let s = Scratch::new("default-acl");
    let old = s.put("old", "old", 0o644);
    give_default_acl(&s.path(""));
    let new = s.path("new");
    write(&content(&old, "new")).unwrap();
    write(&content(&new, "new")).unwrap();
    assert!(!has_acl(&old), "a file that replaces one without an ACL");
    assert_eq!(mode(&old), 0o644);
    assert!(has_acl(&new), "a new file");
    assert_eq!(mode(&new), 0o644);
}

#[test]
fn a_copy_that_cannot_have_the_acl_is_private() {
    let s = Scratch::new("private-copy");
    let file = s.put("file", "old", 0o644);
    extended::give_acl(&file);
    let backup = s.path("backup");
    let recorder = Arc::new(Recorder {
        copy_without_acl: true,
        ..Recorder::default()
    });
    let request = WriteRequest {
        backup: Some(backup.clone()),
        ..content(&file, "new")
    };
    write_on(&Traced(recorder), &request).unwrap();
    assert!(extended::has_acl(&file));
    assert!(!extended::has_acl(&backup));
    assert_eq!(mode(&backup), 0o600);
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
                "Attributes",
                "Owner",
                "Mode",
                "Label",
                "label of old",
                "label of the new file",
                "set label system_u:object_r:etc_t:s0",
                "FlushFile",
                "Rename",
                "FlushDirectory",
            ],
            Ok(0),
        ),
        (
            "a file system with one label for all its files refuses to set it",
            old.clone(),
            Recorder {
                selinux: true,
                label: Some(label.clone()),
                one_label: true,
                label_fails: true,
                ..Recorder::default()
            },
            vec![
                "Create",
                "Content",
                "Attributes",
                "Owner",
                "Mode",
                "Label",
                "label of old",
                "label of the new file",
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
            "a label that cannot be given fails before the rename, whatever the system says",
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
                "Attributes",
                "Owner",
                "Mode",
                "Label",
                "label of old",
                "label of the new file",
                "set label system_u:object_r:etc_t:s0",
            ],
            Err(Code::PERMISSION_DENIED),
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
                "Attributes",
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
        let recorder = Arc::new(recorder);
        s.put("old", "old", 0o644);
        let result = write_on(
            &Traced(recorder.clone()),
            &content(&path, &format!("content {n}")),
        );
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

/// What `directory`, `link` and `create` make gets the label of the policy,
/// what they find keeps its own, and a problem with a label is a warning.
#[test]
fn what_a_call_makes_gets_the_label_of_the_policy() {
    let s = Scratch::new("made");
    fs::create_dir(s.path("there")).unwrap();
    std::os::unix::fs::symlink("to", s.path("link")).unwrap();
    std::os::unix::fs::symlink("elsewhere", s.path("old-link")).unwrap();
    let directory = |machine: &Traced, path: &str, watch: &Watch<'_>| {
        let request = DirectoryRequest {
            path: path.to_owned(),
            ..DirectoryRequest::default()
        };
        machine.directory(&request, watch)
    };
    let link = |machine: &Traced, path: &str, watch: &Watch<'_>| machine.link(path, "to", watch);
    let create = |machine: &Traced, path: &str, watch: &Watch<'_>| {
        let request = CreateRequest {
            path: path.to_owned(),
            content: b"secret".to_vec(),
            owner: None,
            group: None,
            mode: 0o600,
        };
        machine
            .create(&request, watch)
            .map(|created| match created {
                Created::New { warnings, .. } => Written {
                    changed: true,
                    warnings,
                },
                Created::Exists(_) => false.into(),
            })
    };
    type Call<'a> = &'a dyn Fn(&Traced, &str, &Watch<'_>) -> Result<Written, Failure>;
    let rows: [(&str, Call<'_>, &str, &[&str]); 8] = [
        ("a new directory", &directory, "new", &["new"]),
        (
            "a new directory and those on the way",
            &directory,
            "a/b/c",
            &["a", "b", "c"],
        ),
        ("a directory that exists", &directory, "there", &[]),
        ("a new link", &link, "new-link", &["new-link"]),
        ("a link that replaces one", &link, "old-link", &["old-link"]),
        ("a link that exists", &link, "link", &[]),
        ("a new file of create", &create, "file", &["file"]),
        ("a file that exists", &create, "file", &[]),
    ];
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    for fails in [false, true] {
        for (name, call, path, labels) in rows {
            let name = format!("{name}, a restorecon that fails: {fails}");
            let recorder = Arc::new(Recorder {
                selinux: true,
                restorecon_fails: fails,
                ..Recorder::default()
            });
            let done = call(&Traced(recorder.clone()), &s.path(path), &watch)
                .unwrap_or_else(|f| panic!("{name}: {f}"));
            let labeled: Vec<String> = recorder
                .log()
                .iter()
                .filter_map(|line| line.strip_prefix("restorecon ").map(str::to_owned))
                .collect();
            assert_eq!(labeled, labels, "{name}");
            let made = !labels.is_empty();
            assert_eq!(done.changed, made, "{name}");
            let warnings = if fails { labels.len() } else { 0 };
            assert_eq!(done.warnings.len(), warnings, "{name}: {:?}", done.warnings);
        }
        // The second round makes everything again.
        fs::remove_dir(s.path("new")).unwrap();
        fs::remove_dir_all(s.path("a")).unwrap();
        fs::remove_file(s.path("new-link")).unwrap();
        fs::remove_file(s.path("old-link")).unwrap();
        std::os::unix::fs::symlink("elsewhere", s.path("old-link")).unwrap();
        fs::remove_file(s.path("file")).unwrap();
    }
}

/// A directory whose owner is refused has its label: the next try finds it
/// and does not label a directory that exists.
#[test]
fn a_new_directory_has_its_label_before_a_later_step_fails() {
    if root() {
        eprintln!("skipped: root may give a directory to anybody");
        return;
    }
    let s = Scratch::new("early");
    let recorder = Arc::new(Recorder {
        selinux: true,
        ..Recorder::default()
    });
    let clock = SystemClock::new();
    let request = DirectoryRequest {
        path: s.path("a/new"),
        owner: Some("0".to_owned()),
        ..DirectoryRequest::default()
    };
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    let failure = Traced(recorder.clone())
        .directory(&request, &watch)
        .unwrap_err();
    assert_eq!(failure.code, Code::PERMISSION_DENIED, "{failure}");
    assert!(failure.changed, "{failure}");
    let log = recorder.log();
    assert!(
        log.contains(&"restorecon a".to_owned()) && log.contains(&"restorecon new".to_owned()),
        "{log:?}"
    );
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
    let recorder = Arc::new(Recorder::default());
    let request = WriteRequest {
        group: Some(own.to_string()),
        mode: Some(0o640),
        ..content(&file, "password = x\n")
    };
    assert!(
        write_on(&Traced(recorder.clone()), &request)
            .unwrap()
            .changed
    );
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
        let recorder = Arc::new(Recorder {
            copy_without_owner: refused,
            ..Recorder::default()
        });
        let request = WriteRequest {
            backup: Some(copy.clone()),
            ..content(&file, "new")
        };
        assert!(
            write_on(&Traced(recorder.clone()), &request)
                .unwrap()
                .changed
        );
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

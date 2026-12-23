//! The calls on files of the machine `local` in a temporary directory, by
//! the rules of operations.md, chapter 4, and the steps of a write of
//! design/runtime.md, section 6.

use std::ffi::CString;
use std::fs;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rcl_rt::Code;
use rcl_rt::clock::{SystemClock, Watch};
use rcl_rt::host::local::{Local, Os, Step, System, Traced};
use rcl_rt::host::{
    DirectoryRequest, Failure, FileInfo, FileKind, Machine, Progress, Removal, Source,
    WriteRequest, Written,
};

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

fn fifo(path: &str) {
    let c = CString::new(path).unwrap();
    // SAFETY: `c` is a valid C string for the call.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0, "{path}");
}

fn code(result: Result<impl std::fmt::Debug, Failure>) -> Code {
    match result {
        Ok(v) => panic!("expected a failure, got {v:?}"),
        Err(f) => f.code,
    }
}

fn mode(path: &str) -> u32 {
    fs::metadata(path).unwrap().mode() & 0o7777
}

fn inode(path: &str) -> u64 {
    fs::metadata(path).unwrap().ino()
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

/// The kind, the size and the mode that `stat` gives.
type Described = (FileKind, u64, u32);

#[test]
fn stat_describes_a_link_and_gives_none_for_nothing() {
    let s = Scratch::new("stat");
    let file = s.put("file", "text", 0o640);
    let link = s.path("link");
    symlink("file", &link).unwrap();
    let rows: [(&str, String, Option<Described>); 5] = [
        ("a file", file.clone(), Some((FileKind::File, 4, 0o640))),
        (
            "a link is not followed",
            link.clone(),
            Some((FileKind::Link, 0, 0)),
        ),
        (
            "a directory has the size 0",
            s.path(""),
            Some((FileKind::Directory, 0, 0)),
        ),
        ("nothing", s.path("none"), None),
        ("a path through a file", format!("{file}/x"), None),
    ];
    for (name, path, want) in rows {
        let got = Local.stat(&path).unwrap();
        match (got, want) {
            (None, None) => {}
            (Some(info), Some((kind, size, bits))) => {
                assert_eq!((info.kind, info.size), (kind, size), "{name}");
                assert_eq!(info.path, path, "{name}");
                if kind == FileKind::File {
                    assert_eq!(info.mode, bits, "{name}");
                }
            }
            (got, _) => panic!("{name}: {got:?}"),
        }
    }
}

#[test]
fn list_gives_the_entries_in_the_order_of_their_names() {
    let s = Scratch::new("list");
    fs::create_dir(s.path("dir")).unwrap();
    // Not "B" next to "b": the file system of macOS ignores the case.
    for name in ["b", "a", "C", ".hidden", "é", "z"] {
        s.put(&format!("dir/{name}"), "", 0o644);
    }
    fs::create_dir(s.path("dir/sub")).unwrap();
    s.put("dir/sub/deep", "", 0o644);
    symlink("a", s.path("dir/link")).unwrap();
    symlink("dir", s.path("to-dir")).unwrap();
    symlink("none", s.path("dangling")).unwrap();
    let file = s.put("file", "", 0o644);
    fifo(&s.path("pipe"));

    let names = |infos: &[FileInfo]| infos.iter().map(|i| i.name.clone()).collect::<Vec<_>>();
    let want = [".hidden", "C", "a", "b", "link", "sub", "z", "é"];
    let dir = Local.list(&s.path("dir")).unwrap();
    assert_eq!(names(&dir), want);
    assert_eq!(dir[4].kind, FileKind::Link, "a link is not followed");
    assert_eq!(dir[5].kind, FileKind::Directory);
    assert_eq!(dir[0].path, format!("{}/.hidden", s.path("dir")));
    let slash = Local.list(&format!("{}/", s.path("dir"))).unwrap();
    assert_eq!(
        slash[0].path,
        format!("{}/.hidden", s.path("dir")),
        "no second slash"
    );
    let through = Local.list(&s.path("to-dir")).unwrap();
    assert_eq!(names(&through), want, "a link to a directory");

    let rows = [
        ("nothing", s.path("none"), Code::FILE_NOT_FOUND),
        (
            "a link to nothing",
            s.path("dangling"),
            Code::FILE_NOT_FOUND,
        ),
        ("a file", file, Code::WRONG_FILE_KIND),
        ("a named pipe", s.path("pipe"), Code::WRONG_FILE_KIND),
    ];
    for (name, path, want) in rows {
        assert_eq!(code(Local.list(&path)), want, "{name}");
    }
}

#[test]
fn list_fails_on_a_name_that_is_not_text() {
    let s = Scratch::new("list-bytes");
    let name = std::ffi::OsStr::from_bytes(b"bad-\xff");
    match fs::write(s.0.join(name), "") {
        Ok(()) => assert_eq!(code(Local.list(&s.path(""))), Code::NOT_TEXT),
        // APFS takes only names in UTF-8, so the case cannot happen there.
        Err(e) => assert_eq!(e.raw_os_error(), Some(libc::EILSEQ), "{e}"),
    }
}

#[test]
fn read_opens_a_regular_file_only() {
    let s = Scratch::new("read");
    let file = s.put("file", "héllo\n", 0o644);
    symlink("file", s.path("link")).unwrap();
    symlink("none", s.path("dangling")).unwrap();
    fifo(&s.path("pipe"));
    let mut text = String::new();
    Local
        .read(&s.path("link"))
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "héllo\n", "a link is followed");

    let rows = [
        ("nothing", s.path("none"), Code::FILE_NOT_FOUND),
        (
            "a link to nothing",
            s.path("dangling"),
            Code::FILE_NOT_FOUND,
        ),
        (
            "a path through a file",
            format!("{file}/x"),
            Code::FILE_NOT_FOUND,
        ),
        ("a directory", s.path(""), Code::WRONG_FILE_KIND),
        (
            "a named pipe is not opened",
            s.path("pipe"),
            Code::WRONG_FILE_KIND,
        ),
    ];
    for (name, path, want) in rows {
        assert_eq!(code(Local.read(&path).map(|_| ())), want, "{name}");
    }
    if !root() {
        let locked = s.put("locked", "secret", 0o000);
        assert_eq!(
            code(Local.read(&locked).map(|_| ())),
            Code::PERMISSION_DENIED
        );
    }
}

#[test]
fn open_gives_the_size_with_the_content() {
    let s = Scratch::new("open");
    s.put("file", "héllo", 0o644);
    symlink("file", s.path("link")).unwrap();
    for name in ["file", "link"] {
        let (size, mut content) = Local.open(&s.path(name)).unwrap();
        let mut text = String::new();
        content.read_to_string(&mut text).unwrap();
        assert_eq!((size, text.as_str()), (6, "héllo"), "{name}");
    }
    for (name, want) in [("none", Code::FILE_NOT_FOUND), ("", Code::WRONG_FILE_KIND)] {
        assert_eq!(code(Local.open(&s.path(name)).map(|_| ())), want, "{name}");
    }
}

/// A write, what it should give, and what the target holds afterwards.
struct WriteRow {
    name: &'static str,
    request: WriteRequest,
    changed: bool,
    text: &'static str,
    mode: u32,
    replaced: bool,
}

#[test]
fn write_replaces_a_file_only_when_something_differs() {
    let s = Scratch::new("write");
    let file = s.path("file");
    let reset = || {
        let _ = fs::remove_file(&file);
        s.put("file", "old\n", 0o640);
    };
    let rows = [
        WriteRow {
            name: "the same content, owner, group and mode",
            request: content(&file, "old\n"),
            changed: false,
            text: "old\n",
            mode: 0o640,
            replaced: false,
        },
        WriteRow {
            name: "only the mode differs: it is set in place",
            request: WriteRequest {
                mode: Some(0o600),
                ..content(&file, "old\n")
            },
            changed: true,
            text: "old\n",
            mode: 0o600,
            replaced: false,
        },
        WriteRow {
            name: "other content keeps the mode of the old file",
            request: content(&file, "new\n"),
            changed: true,
            text: "new\n",
            mode: 0o640,
            replaced: true,
        },
        WriteRow {
            name: "other content with a mode",
            request: WriteRequest {
                mode: Some(0o604),
                ..content(&file, "new\n")
            },
            changed: true,
            text: "new\n",
            mode: 0o604,
            replaced: true,
        },
        WriteRow {
            name: "no content: only the mode",
            request: WriteRequest {
                path: file.clone(),
                mode: Some(0o644),
                ..WriteRequest::default()
            },
            changed: true,
            text: "old\n",
            mode: 0o644,
            replaced: false,
        },
        WriteRow {
            name: "no content and nothing to set",
            request: WriteRequest {
                path: file.clone(),
                ..WriteRequest::default()
            },
            changed: false,
            text: "old\n",
            mode: 0o640,
            replaced: false,
        },
        WriteRow {
            name: "the owner and the group as IDs that it has",
            request: WriteRequest {
                owner: Some(fs::metadata(s.path("")).unwrap().uid().to_string()),
                group: Some(fs::metadata(s.path("")).unwrap().gid().to_string()),
                ..content(&file, "new\n")
            },
            changed: true,
            text: "new\n",
            mode: 0o640,
            replaced: true,
        },
        WriteRow {
            name: "only compare",
            request: WriteRequest {
                compare: true,
                ..content(&file, "new\n")
            },
            changed: true,
            text: "old\n",
            mode: 0o640,
            replaced: false,
        },
    ];
    for row in rows {
        reset();
        let before = inode(&file);
        let written = write(&row.request).unwrap_or_else(|f| panic!("{}: {f}", row.name));
        assert_eq!(written.changed, row.changed, "{}", row.name);
        assert!(
            written.warnings.is_empty(),
            "{}: {:?}",
            row.name,
            written.warnings
        );
        assert_eq!(fs::read_to_string(&file).unwrap(), row.text, "{}", row.name);
        assert_eq!(mode(&file), row.mode, "{}", row.name);
        assert_eq!(inode(&file) != before, row.replaced, "{}", row.name);
        assert_eq!(s.leftovers(), Vec::<String>::new(), "{}", row.name);
    }
}

#[test]
fn a_new_file_gets_its_mode_whatever_the_mask_is() {
    let s = Scratch::new("new");
    // SAFETY: umask only sets the mask of the process and gives the old one.
    let old = unsafe { libc::umask(0o077) };
    let rows = [
        ("plain", false, None, 0o644),
        ("sensitive", true, None, 0o600),
        ("with a mode", false, Some(0o640), 0o640),
    ];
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
    for ((name, _, _, want), (path, written)) in rows.iter().zip(results) {
        assert!(written.unwrap().changed, "{name}");
        assert_eq!(mode(&path), *want, "{name}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "text", "{name}");
    }
}

#[test]
fn write_follows_a_link_and_keeps_it() {
    let s = Scratch::new("write-link");
    s.put("file", "old", 0o644);
    symlink("file", s.path("link")).unwrap();
    symlink("new", s.path("dangling")).unwrap();
    assert!(write(&content(&s.path("link"), "new")).unwrap().changed);
    assert_eq!(fs::read_to_string(s.path("file")).unwrap(), "new");
    assert!(fs::symlink_metadata(s.path("link")).unwrap().is_symlink());
    assert!(
        write(&content(&s.path("dangling"), "made"))
            .unwrap()
            .changed
    );
    assert_eq!(
        fs::read_to_string(s.path("new")).unwrap(),
        "made",
        "a link to nothing"
    );
    assert!(
        fs::symlink_metadata(s.path("dangling"))
            .unwrap()
            .is_symlink()
    );
}

#[test]
fn write_fails_before_it_changes_anything() {
    let s = Scratch::new("write-fails");
    let file = s.put("file", "old", 0o644);
    fs::create_dir(s.path("dir")).unwrap();
    fifo(&s.path("pipe"));
    let mut rows = vec![
        (
            "a missing directory",
            content(&s.path("none/file"), "x"),
            Code::FILE_NOT_FOUND,
        ),
        (
            "a directory on the way is a file",
            content(&format!("{file}/x"), "x"),
            Code::FILE_NOT_FOUND,
        ),
        (
            "a directory",
            content(&s.path("dir"), "x"),
            Code::WRONG_FILE_KIND,
        ),
        (
            "a named pipe",
            content(&s.path("pipe"), "x"),
            Code::WRONG_FILE_KIND,
        ),
        (
            "no content for nothing",
            WriteRequest {
                path: s.path("none"),
                mode: Some(0o644),
                ..WriteRequest::default()
            },
            Code::FILE_NOT_FOUND,
        ),
        (
            "an owner that the machine does not know",
            WriteRequest {
                owner: Some("no-such-user-of-rcl".to_owned()),
                ..content(&file, "new")
            },
            Code::FILE_ERROR,
        ),
        (
            "a group that the machine does not know",
            WriteRequest {
                group: Some("no-such-group-of-rcl".to_owned()),
                ..content(&file, "new")
            },
            Code::FILE_ERROR,
        ),
        (
            "a validation that fails",
            WriteRequest {
                validate: Some(strs(&["false"])),
                ..content(&file, "new")
            },
            Code::VALIDATION_FAILED,
        ),
        (
            "a validation that cannot start",
            WriteRequest {
                validate: Some(strs(&["no-such-program-of-rcl"])),
                ..content(&file, "new")
            },
            Code::VALIDATION_FAILED,
        ),
    ];
    if !root() {
        rows.push((
            "an owner that cannot be given",
            WriteRequest {
                owner: Some("0".to_owned()),
                ..content(&file, "new")
            },
            Code::PERMISSION_DENIED,
        ));
        rows.push((
            "an owner by name that cannot be given",
            WriteRequest {
                owner: Some("root".to_owned()),
                ..content(&file, "new")
            },
            Code::PERMISSION_DENIED,
        ));
    }
    for (name, request, want) in rows {
        let before = inode(&file);
        let failure = write(&request).expect_err(name);
        assert_eq!(failure.code, want, "{name}: {failure}");
        assert!(!failure.changed, "{name}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "old", "{name}");
        assert_eq!(inode(&file), before, "{name}");
        assert_eq!(s.leftovers(), Vec::<String>::new(), "{name}");
    }
    if !root() {
        let locked = s.put("locked", "secret", 0o000);
        let failure = write(&content(&locked, "new")).unwrap_err();
        assert_eq!(
            failure.code,
            Code::PERMISSION_DENIED,
            "a file that may not be read"
        );
    }
}

#[test]
fn validate_gets_the_new_file_as_its_last_argument() {
    let s = Scratch::new("validate");
    let file = s.put("file", "old", 0o644);
    let check = |script: &str| WriteRequest {
        validate: Some(strs(&["sh", "-c", script, "validate"])),
        ..content(&file, "new")
    };
    assert!(write(&check(r#"grep -q new "$1""#)).unwrap().changed);
    assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    let failure = write(&WriteRequest {
        content: Some(b"other".to_vec()),
        ..check(r#"echo "line 1"; echo "no good: $(cat "$1")" >&2; exit 3"#)
    })
    .unwrap_err();
    assert_eq!(failure.code, Code::VALIDATION_FAILED);
    assert!(
        failure.message.contains("exit code 3"),
        "{}",
        failure.message
    );
    assert!(
        failure.message.contains("no good: other"),
        "{}",
        failure.message
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "new");
    assert_eq!(s.leftovers(), Vec::<String>::new());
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

/// A reader that gives `text` and then ends or fails.
struct Broken {
    text: &'static [u8],
    failure: Option<io::Error>,
}

impl Read for Broken {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.text.is_empty() {
            return self.failure.take().map_or(Ok(0), Err);
        }
        self.text.read(buf)
    }
}

/// A reader that always has to wait.
struct Stalled;

impl Read for Stalled {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        std::thread::sleep(std::time::Duration::from_millis(1));
        Err(io::ErrorKind::WouldBlock.into())
    }
}

fn write_from(
    request: &WriteRequest,
    from: &mut (dyn Read + Send),
    deadline: Option<i64>,
) -> Result<Written, Failure> {
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline,
    };
    Local.write_from(request, Source::Reader(Box::new(from)), &watch)
}

/// `write_from` keeps the rules of `write`, although it learns only from
/// the reader whether the content differs.
#[test]
fn write_from_replaces_a_file_only_when_the_content_differs() {
    let s = Scratch::new("write-from");
    // Content of more than one piece, and one that differs at its end.
    let long = "0123456789".repeat(20_000);
    let other = format!("{}x", &long[1..]);
    // The old content with its mode, the new content, the mode of the
    // request, whether the write changes the file, its mode afterwards, and
    // whether another file took its place.
    type Row<'a> = (
        Option<(&'a str, u32)>,
        &'a str,
        Option<u32>,
        bool,
        u32,
        bool,
    );
    let rows: [Row<'_>; 9] = [
        (None, "new", None, true, 0o644, true),
        (None, "", Some(0o600), true, 0o600, true),
        (Some(("old", 0o640)), "new", None, true, 0o640, true),
        (Some(("same", 0o640)), "same", None, false, 0o640, false),
        (
            Some(("same", 0o640)),
            "same",
            Some(0o640),
            false,
            0o640,
            false,
        ),
        (
            Some(("same", 0o640)),
            "same",
            Some(0o600),
            true,
            0o600,
            false,
        ),
        (Some((&long, 0o644)), &long, None, false, 0o644, false),
        (Some((&long, 0o644)), &other, None, true, 0o644, true),
        (Some((&long, 0o644)), &long[1..], None, true, 0o644, true),
    ];
    for (i, (old, new, bits, changed, after, replaced)) in rows.into_iter().enumerate() {
        let name = format!("file{i}");
        let path = s.path(&name);
        let before = old.map(|(text, mode)| inode(&s.put(&name, text, mode)));
        let request = WriteRequest {
            path: path.clone(),
            mode: bits,
            // It must not run when the file stays.
            validate: (!replaced).then(|| strs(&["false"])),
            ..WriteRequest::default()
        };
        let written = write_from(&request, &mut new.as_bytes(), None).unwrap();
        assert_eq!(written.changed, changed, "{name}");
        assert_eq!(fs::read_to_string(&path).unwrap(), new, "{name}");
        assert_eq!(mode(&path), after, "{name}");
        assert_eq!(before != Some(inode(&path)), replaced, "{name}");
        assert_eq!(s.leftovers(), Vec::<String>::new(), "{name}");
    }

    // A dry run compares without reading the content.
    let mut unread = Broken {
        text: b"text",
        failure: None,
    };
    let request = WriteRequest {
        path: s.path("none"),
        compare: true,
        ..WriteRequest::default()
    };
    let written = write_from(&request, &mut unread, None).unwrap();
    assert!(written.changed);
    assert_eq!(unread.text, b"text");
    assert!(!fs::exists(s.path("none")).unwrap());
}

/// A file of the same machine is a source by its path. One that cannot be
/// read leaves the target.
#[test]
fn a_file_of_the_machine_is_the_content_of_another_one() {
    let s = Scratch::new("copy");
    let from = s.put("from", "text", 0o600);
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    let request = WriteRequest {
        path: s.path("to"),
        ..WriteRequest::default()
    };
    let copy = |from: &str| Local.write_from(&request, Source::File(from.to_owned()), &watch);
    assert!(copy(&from).unwrap().changed);
    assert_eq!(fs::read_to_string(s.path("to")).unwrap(), "text");
    assert!(!copy(&from).unwrap().changed);
    for (path, code) in [
        (s.path("none"), Code::FILE_NOT_FOUND),
        (s.path("."), Code::WRONG_FILE_KIND),
    ] {
        let failure = copy(&path).unwrap_err();
        assert_eq!(
            (failure.code, failure.progress),
            (code, Progress::Completed)
        );
    }
    assert_eq!(fs::read_to_string(s.path("to")).unwrap(), "text");
}

#[test]
fn a_reader_that_fails_leaves_the_target() {
    let s = Scratch::new("broken-reader");
    let file = s.put("file", "old", 0o644);
    // The failure that the error of the reader holds, and the code and the
    // progress of the write.
    type Row = (Option<(Code, Progress)>, Code, Progress);
    let rows: [Row; 4] = [
        (
            Some((Code::TRANSFER_INTERRUPTED, Progress::Unknown)),
            Code::TRANSFER_INTERRUPTED,
            Progress::Completed,
        ),
        (
            Some((Code::SERVER_UNREACHABLE, Progress::NotStarted)),
            Code::SERVER_UNREACHABLE,
            Progress::NotStarted,
        ),
        (
            Some((Code::CONNECTION_LOST, Progress::Unknown)),
            Code::CONNECTION_LOST,
            Progress::Unknown,
        ),
        (None, Code::FILE_ERROR, Progress::Completed),
    ];
    let request = |path: String| WriteRequest {
        path,
        ..WriteRequest::default()
    };
    for (failure, want, progress) in rows {
        for path in [file.clone(), s.path("new")] {
            let mut from = Broken {
                text: b"half",
                failure: Some(match failure {
                    Some((code, progress)) => {
                        io::Error::other(Failure::new(code, progress, "stopped"))
                    }
                    None => io::Error::other("a disk error"),
                }),
            };
            let got = write_from(&request(path), &mut from, None).unwrap_err();
            assert_eq!((got.code, got.progress), (want, progress), "{got}");
            assert!(!got.changed, "{got}");
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), "old");
        assert!(!fs::exists(s.path("new")).unwrap());
        assert_eq!(s.leftovers(), Vec::<String>::new());
    }

    // The deadline of the step ends a write whose content has to wait, and
    // one whose content does not end.
    let got = write_from(&request(file.clone()), &mut Stalled, Some(50_000_000)).unwrap_err();
    assert_eq!((got.code, got.changed), (Code::TIMEOUT, false));
    let got = write_from(&request(file.clone()), &mut io::repeat(b'x'), Some(0)).unwrap_err();
    assert_eq!((got.code, got.changed), (Code::TIMEOUT, false));
    assert_eq!(fs::read_to_string(&file).unwrap(), "old");
    assert_eq!(s.leftovers(), Vec::<String>::new());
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

#[test]
fn backup_copies_the_old_content_only_when_it_changes() {
    let s = Scratch::new("backup");
    let file = s.put("file", "v1", 0o640);
    let backup = s.path("file.bak");
    let request = |text: &str| WriteRequest {
        backup: Some(backup.clone()),
        ..content(&file, text)
    };
    assert!(write(&request("v2")).unwrap().changed);
    assert_eq!(fs::read_to_string(&backup).unwrap(), "v1");
    assert_eq!(
        mode(&backup),
        0o640,
        "the copy has the mode of the old file"
    );
    assert!(!write(&request("v2")).unwrap().changed);
    assert_eq!(
        fs::read_to_string(&backup).unwrap(),
        "v1",
        "the same content makes no copy"
    );
    assert!(write(&request("v3")).unwrap().changed);
    assert_eq!(fs::read_to_string(&backup).unwrap(), "v2");

    symlink("file", s.path("link")).unwrap();
    let linked = s.path("link.bak");
    let via_link = WriteRequest {
        backup: Some(linked.clone()),
        ..content(&s.path("link"), "v4")
    };
    assert!(write(&via_link).unwrap().changed);
    assert_eq!(fs::read_to_string(&linked).unwrap(), "v3");
    assert_eq!(mode(&linked), 0o600, "a copy through a link");

    symlink("file", s.path("trap.bak")).unwrap();
    let rows = [
        (
            "a copy through a link",
            s.path("trap.bak"),
            Code::WRONG_FILE_KIND,
        ),
        (
            "a copy in a missing directory",
            s.path("none/file.bak"),
            Code::FILE_NOT_FOUND,
        ),
    ];
    for (name, path, want) in rows {
        let failure = write(&WriteRequest {
            backup: Some(path),
            ..content(&file, "v5")
        })
        .unwrap_err();
        assert_eq!(failure.code, want, "{name}: {failure}");
        assert!(!failure.changed, "{name}");
        assert_eq!(fs::read_to_string(&file).unwrap(), "v4", "{name}");
        assert_eq!(s.leftovers(), Vec::<String>::new(), "{name}");
    }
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

#[test]
fn directory_makes_a_directory_with_its_mode() {
    let s = Scratch::new("directory");
    let file = s.put("file", "", 0o644);
    symlink(".", s.path("link")).unwrap();
    let dir = |path: String, mode: Option<u32>| DirectoryRequest {
        path,
        mode,
        ..DirectoryRequest::default()
    };
    // SAFETY: umask only sets the mask of the process and gives the old one.
    let old = unsafe { libc::umask(0o077) };
    let made = Local.directory(&dir(s.path("a/b/c"), None));
    // SAFETY: as above.
    unsafe { libc::umask(old) };
    assert!(made.unwrap());
    assert_eq!(mode(&s.path("a/b/c")), 0o755, "a new directory gets 0o755");
    assert!(fs::metadata(s.path("a/b")).unwrap().is_dir());

    fs::set_permissions(s.path("a"), fs::Permissions::from_mode(0o2750)).unwrap();
    let rows = [
        ("the same mode", dir(s.path("a"), Some(0o750)), Ok(false)),
        ("no mode", dir(s.path("a"), None), Ok(false)),
        (
            "another mode keeps the bits above 0o777",
            dir(s.path("a"), Some(0o755)),
            Ok(true),
        ),
        (
            "an owner that the machine does not know",
            DirectoryRequest {
                owner: Some("no-such-user-of-rcl".to_owned()),
                ..dir(s.path("a"), None)
            },
            Err(Code::FILE_ERROR),
        ),
        (
            "a file",
            dir(file.clone(), None),
            Err(Code::WRONG_FILE_KIND),
        ),
        (
            "a link to a directory",
            dir(s.path("link"), None),
            Err(Code::WRONG_FILE_KIND),
        ),
        (
            "a file on the way",
            dir(format!("{file}/x/y"), None),
            Err(Code::WRONG_FILE_KIND),
        ),
    ];
    for (name, request, want) in rows {
        let got = Local.directory(&request).map_err(|f| f.code);
        assert_eq!(got, want, "{name}");
    }
    assert_eq!(mode(&s.path("a")), 0o2755);
}

#[test]
fn remove_takes_only_the_kind_it_is_given() {
    let s = Scratch::new("remove");
    let file = s.put("file", "", 0o644);
    let target = s.put("target", "", 0o644);
    symlink("target", s.path("link")).unwrap();
    fs::create_dir(s.path("empty")).unwrap();
    fs::create_dir(s.path("full")).unwrap();
    s.put("full/x", "", 0o644);
    let rows = [
        ("a file", file, Removal::File, Ok(true)),
        (
            "a link is removed itself",
            s.path("link"),
            Removal::File,
            Ok(true),
        ),
        ("nothing", s.path("none"), Removal::File, Ok(false)),
        (
            "a directory as a file",
            s.path("empty"),
            Removal::File,
            Err(Code::WRONG_FILE_KIND),
        ),
        (
            "an empty directory",
            s.path("empty"),
            Removal::Directory,
            Ok(true),
        ),
        (
            "no directory",
            s.path("empty"),
            Removal::Directory,
            Ok(false),
        ),
        (
            "a directory that is not empty",
            s.path("full"),
            Removal::Directory,
            Err(Code::FILE_ERROR),
        ),
        (
            "a file as a directory",
            target.clone(),
            Removal::Directory,
            Err(Code::WRONG_FILE_KIND),
        ),
    ];
    for (name, path, removal, want) in rows {
        assert_eq!(
            Local.remove(&path, removal).map_err(|f| f.code),
            want,
            "{name}"
        );
    }
    assert!(
        fs::metadata(&target).is_ok(),
        "the file behind the link stays"
    );
    assert!(fs::metadata(s.path("full/x")).is_ok());
}

#[test]
fn link_points_a_path_at_a_text() {
    let s = Scratch::new("link");
    let file = s.put("file", "", 0o644);
    fs::create_dir(s.path("dir")).unwrap();
    let link = s.path("link");
    let rows = [
        ("nothing: a new link", link.clone(), "../app", Ok(true)),
        ("a link to the same text", link.clone(), "../app", Ok(false)),
        (
            "the same file by another text",
            link.clone(),
            "/opt/../app",
            Ok(true),
        ),
        ("a file", file, "x", Err(Code::WRONG_FILE_KIND)),
        (
            "a directory",
            s.path("dir"),
            "x",
            Err(Code::WRONG_FILE_KIND),
        ),
        (
            "a missing directory",
            s.path("none/link"),
            "x",
            Err(Code::FILE_NOT_FOUND),
        ),
    ];
    for (name, path, to, want) in rows {
        assert_eq!(Local.link(&path, to).map_err(|f| f.code), want, "{name}");
    }
    assert_eq!(fs::read_link(&link).unwrap(), Path::new("/opt/../app"));
    assert_eq!(s.leftovers(), Vec::<String>::new());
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

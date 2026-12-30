//! The calls on files of `local` (design/runtime.md, section 6, and
//! operations.md, chapter 4).
//!
//! `write` replaces a file by its steps, in this order: compare; a new file
//! next to the target that only the user of the session can read; the
//! content; the ACL and the extended attributes of the old file (`kept`);
//! the owner and the group; the final mode; the SELinux label;
//! the command of `validate`; a flush of the new file; the copy for
//! `backup`; the rename over the target. Content from a reader is compared
//! after it was written to the new file. The rename is the point of
//! success. Every failure comes before it and removes the new file, so the
//! target stays as it was. After it, `restorecon` for a path that had no
//! file and the flush of the directory can only add warnings.
//!
//! A [`System`] answers the questions that depend on the machine, and is
//! asked before each step. Tests give their own to watch the steps, to make
//! one of them fail or hang, and to stand in for SELinux.
//!
//! A helper thread makes the calls, because a file system can hang
//! (`aside`). They ask their [`Caller`] whether they may go on before each
//! step that changes something, and before each piece of a long one.

use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::aside::{Caller, PIECE};
use super::{Local, ids, kept};
use crate::clock::Watch;
use crate::diag::Code;
use crate::host::{
    CreateRequest, Created, DirectoryRequest, ExecRequest, Exit, Failure, FileInfo, FileKind,
    Machine, Progress, Removal, WriteRequest, Written,
};
use crate::message::{Message, public, subject};
use crate::say;

/// The most symbolic links that `write` follows, as `SYMLOOP_MAX` of Linux.
const LINKS: usize = 40;

/// How much of the standard error of `validate` its failure shows.
const TAIL: usize = 2048;

/// A step of `write`, in its order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// The new file is created; only the user of the session can read it.
    Create,
    /// It gets the content.
    Content,
    /// It gets the ACL and the extended attributes of the file that it
    /// replaces.
    Attributes,
    /// It gets the owner and the group.
    Owner,
    /// It gets the final mode.
    Mode,
    /// It gets the SELinux label of the file that it replaces.
    Label,
    /// The command of `validate` checks it.
    Validate,
    /// It is flushed to permanent storage.
    FlushFile,
    /// The old content is copied to `backup`, as a write of its own.
    Backup,
    /// It takes the place of the target.
    Rename,
    /// It is linked to the path as a hard link: the step of `create` in the
    /// place of the rename.
    Link,
    /// What the call made, a file, a directory or a link, gets the label
    /// of the policy.
    Restorecon,
    /// The directory of the target is flushed.
    FlushDirectory,
}

/// What the calls that make or replace something ask the machine.
pub trait System: Send + Sync {
    /// Called before each step with the path of the file that the step
    /// works on: the new file, or the target for the last two steps. An
    /// error fails the step as if the system had given it.
    fn before(&self, step: Step, path: &Path) -> io::Result<()> {
        let _ = (step, path);
        Ok(())
    }

    /// Whether the machine has SELinux.
    fn selinux(&self) -> bool;

    /// The SELinux label of a file, or `None` if it has none.
    fn label(&self, path: &Path) -> io::Result<Option<Vec<u8>>>;

    /// Gives an open file a SELinux label.
    fn set_label(&self, file: &File, label: &[u8]) -> io::Result<()>;

    /// Gives a path the label that the policy has for it.
    fn restorecon(&self, path: &Path) -> io::Result<()>;
}

/// The operating system: SELinux where `/sys/fs/selinux` exists, labels as
/// the extended attribute `security.selinux`, and `restorecon`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Os;

impl System for Os {
    fn selinux(&self) -> bool {
        cfg!(target_os = "linux") && Path::new("/sys/fs/selinux").is_dir()
    }

    fn label(&self, path: &Path) -> io::Result<Option<Vec<u8>>> {
        label::get(path)
    }

    fn set_label(&self, file: &File, label: &[u8]) -> io::Result<()> {
        label::set(file, label)
    }

    fn restorecon(&self, path: &Path) -> io::Result<()> {
        let status = Command::new("restorecon")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            let how = say!("restorecon ended with {}", public(status));
            Err(io::Error::other(how))
        }
    }
}

#[cfg(target_os = "linux")]
mod label {
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    const NAME: &std::ffi::CStr = c"security.selinux";

    pub(super) fn get(path: &Path) -> io::Result<Option<Vec<u8>>> {
        let c = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        let mut buf = vec![0u8; 256];
        loop {
            // SAFETY: both names are valid C strings and `buf` has the
            // length that is given.
            let n = unsafe {
                libc::lgetxattr(
                    c.as_ptr(),
                    NAME.as_ptr(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            if let Ok(n) = usize::try_from(n) {
                buf.truncate(n);
                return Ok(Some(buf));
            }
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::ENODATA | libc::ENOTSUP) => return Ok(None),
                Some(libc::ERANGE) if buf.len() < 64 * 1024 => buf.resize(buf.len() * 4, 0),
                _ => return Err(e),
            }
        }
    }

    pub(super) fn set(file: &File, label: &[u8]) -> io::Result<()> {
        // SAFETY: the name is a valid C string and `label` has the length
        // that is given.
        let rc = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                NAME.as_ptr(),
                label.as_ptr().cast(),
                label.len(),
                0,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod label {
    use std::fs::File;
    use std::io;
    use std::path::Path;

    pub(super) fn get(_: &Path) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    pub(super) fn set(_: &File, _: &[u8]) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

fn fail(code: Code, message: Message) -> Failure {
    Failure::new(code, Progress::Completed, message)
}

/// A failure of the system: `RCL5202` if it does not allow the call,
/// otherwise `RCL5204`. An error that was made from a [`Failure`] is that
/// one: the call has to end.
fn system(e: &io::Error, what: impl Into<Message>, path: &Path) -> Failure {
    let code = match e.raw_os_error() {
        Some(libc::EACCES | libc::EPERM) => Code::PERMISSION_DENIED,
        _ => Code::FILE_ERROR,
    };
    system_with(code, e, what, path)
}

/// As [`system`], with `code` for a failure of the system.
fn system_with(code: Code, e: &io::Error, what: impl Into<Message>, path: &Path) -> Failure {
    if let Some(stopped) = e.get_ref().and_then(|e| e.downcast_ref::<Failure>()) {
        return stopped.clone();
    }
    let what = what.into();
    fail(
        code,
        say!("cannot {} {}: {}", what, subject(path.display()), e),
    )
}

/// Gives `path`, which the call made, the label that the policy has for it.
/// The call did its work, so a problem is a warning, and the limits of the
/// call are not asked.
fn label_new(sys: &dyn System, path: &Path, warnings: &mut Vec<Message>) {
    if !sys.selinux() {
        return;
    }
    let labeled = sys
        .before(Step::Restorecon, path)
        .and_then(|()| sys.restorecon(path));
    if let Err(e) = labeled {
        warnings.push(say!(
            "{} did not get the SELinux label of its path: {}",
            subject(path.display()),
            e
        ));
    }
}

/// The warning that the directory `dir` of `path` was not flushed.
fn unflushed(dir: &Path, path: &Path, e: &io::Error) -> Message {
    say!(
        "the directory {} of {} was not flushed: {}",
        subject(dir.display()),
        subject(path.display()),
        e
    )
}

fn missing(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn not_found(path: &Path) -> Failure {
    fail(
        Code::FILE_NOT_FOUND,
        say!("nothing has the path {}", subject(path.display())),
    )
}

fn no_directory(path: &Path) -> Failure {
    fail(
        Code::FILE_NOT_FOUND,
        say!(
            "the directory of {} does not exist",
            subject(path.display())
        ),
    )
}

/// Whether a path where nothing is asks for a place in a directory that does
/// not exist: a slash at its end asks for a directory. The calls of macOS 15
/// that make a link do not refuse such a path. They follow a link before the
/// slash and make the entry that it names (rnclang/runtime#277).
fn in_no_directory(path: &str) -> bool {
    path.ends_with('/')
}

fn kind_of(metadata: &Metadata) -> FileKind {
    let t = metadata.file_type();
    if t.is_file() {
        FileKind::File
    } else if t.is_dir() {
        FileKind::Directory
    } else if t.is_symlink() {
        FileKind::Link
    } else {
        FileKind::Other
    }
}

fn kind_name(metadata: &Metadata) -> &'static str {
    match kind_of(metadata) {
        FileKind::File => "a regular file",
        FileKind::Directory => "a directory",
        FileKind::Link => "a symbolic link",
        FileKind::Other => "neither a file nor a directory",
    }
}

fn wrong_kind(path: &Path, metadata: &Metadata, wanted: &str) -> Failure {
    fail(
        Code::WRONG_FILE_KIND,
        say!(
            "{} is {}, not {}",
            subject(path.display()),
            public(kind_name(metadata)),
            public(wanted)
        ),
    )
}

fn describe(name: &str, path: String, metadata: &Metadata) -> FileInfo {
    FileInfo {
        name: name.to_owned(),
        path,
        kind: kind_of(metadata),
        size: if metadata.is_file() {
            metadata.len()
        } else {
            0
        },
        modified: metadata.mtime(),
        mode: metadata.mode() & 0o7777,
    }
}

/// The directory of a path: `.` for a bare name. The path counts as it is
/// written: `none/` is a place in the directory `none`, which
/// [`Path::parent`] would not say.
fn parent(path: &Path) -> &Path {
    let bytes = path.as_os_str().as_bytes();
    match bytes.iter().rposition(|b| *b == b'/') {
        None => Path::new("."),
        Some(0) => Path::new("/"),
        Some(end) => Path::new(OsStr::from_bytes(&bytes[..end])),
    }
}

pub(super) fn stat(path: &str) -> Result<Option<FileInfo>, Failure> {
    // A trailing slash would make the system follow the final link.
    // Leave the original spelling in the result and in diagnostics.
    let entry = bare(path);
    match fs::symlink_metadata(entry) {
        Ok(metadata) => {
            let name = entry.rsplit('/').next().unwrap_or_default();
            Ok(Some(describe(name, path.to_owned(), &metadata)))
        }
        Err(e) if missing(&e) => Ok(None),
        Err(e) => Err(system(&e, "examine", Path::new(path))),
    }
}

/// Describes the entries of a directory.
pub(super) fn list(path: &str, caller: &Caller) -> Result<Vec<FileInfo>, Failure> {
    let dir = Path::new(path);
    let entries = fs::read_dir(dir).map_err(|e| match fs::metadata(dir) {
        Ok(metadata) if !metadata.is_dir() => wrong_kind(dir, &metadata, "a directory"),
        Err(m) if missing(&m) => not_found(dir),
        _ => system(&e, "list", dir),
    })?;
    let mut infos = Vec::new();
    for entry in entries {
        caller.check()?;
        let entry = entry.map_err(|e| system(&e, "list", dir))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Err(fail(
                Code::NOT_TEXT,
                say!(
                    "{} holds a name that is not valid UTF-8: {}",
                    subject(path),
                    subject(name.to_string_lossy())
                ),
            ));
        };
        // The entry itself: a link is not followed.
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(system(&e, "examine", &entry.path())),
        };
        let full = if path.ends_with('/') {
            format!("{path}{name}")
        } else {
            format!("{path}/{name}")
        };
        infos.push(describe(name, full, &metadata));
    }
    infos.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(infos)
}

/// Opens a regular file and says how many bytes it has.
pub(super) fn open(path: &str) -> Result<(u64, File), Failure> {
    let p = Path::new(path);
    let opened = |e: io::Error| {
        if missing(&e) {
            not_found(p)
        } else {
            system(&e, "read", p)
        }
    };
    // Look before opening: opening a pipe or a device can wait or act.
    let metadata = fs::metadata(p).map_err(opened)?;
    if !metadata.is_file() {
        return Err(wrong_kind(p, &metadata, "a regular file"));
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(p)
        .map_err(opened)?;
    // The entry can have changed between the two calls.
    let metadata = file.metadata().map_err(|e| system(&e, "read", p))?;
    if !metadata.is_file() {
        return Err(wrong_kind(p, &metadata, "a regular file"));
    }
    blocking(&file).map_err(|e| system(&e, "read", p))?;
    Ok((metadata.len(), file))
}

/// Clears `O_NONBLOCK`.
fn blocking(file: &File) -> io::Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: `fd` is open for the call; F_GETFL and F_SETFL take and give
    // plain integers.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: as above.
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Follows the symbolic links at the end of a path. Gives the path of the
/// entry that is not a link, or of nothing, and whether a link was
/// followed.
fn follow(path: &str) -> Result<(PathBuf, bool), Failure> {
    let mut p = PathBuf::from(path);
    let mut linked = false;
    for _ in 0..LINKS {
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => {
                let to = fs::read_link(&p).map_err(|e| system(&e, "read the link", &p))?;
                p = if to.is_absolute() {
                    to
                } else {
                    parent(&p).join(to)
                };
                linked = true;
            }
            _ => return Ok((p, linked)),
        }
    }
    Err(fail(
        Code::FILE_ERROR,
        say!(
            "{} passes through more than {} symbolic links",
            subject(path),
            LINKS
        ),
    ))
}

/// The owner, the group and the mode that a call asks for, as IDs.
struct Wanted {
    uid: Option<u32>,
    gid: Option<u32>,
    mode: Option<u32>,
}

impl Wanted {
    fn resolve(
        owner: Option<&str>,
        group: Option<&str>,
        mode: Option<u32>,
    ) -> Result<Wanted, Failure> {
        Ok(Wanted {
            uid: owner.map(ids::user).transpose()?,
            gid: group.map(ids::group).transpose()?,
            mode,
        })
    }
}

/// Sets the owner and the group of an entry that exists, then its mode,
/// where they differ. `bits` are the bits of the mode that count. Changing
/// the owner can clear the set-user-ID and set-group-ID bits, so the mode
/// is compared again after it.
fn set_attributes(
    path: &Path,
    metadata: &Metadata,
    wanted: &Wanted,
    bits: u32,
    compare: bool,
    caller: &Caller,
) -> Result<bool, Failure> {
    let uid = wanted.uid.filter(|u| *u != metadata.uid());
    let gid = wanted.gid.filter(|g| *g != metadata.gid());
    let old = metadata.mode() & bits;
    let mode = wanted.mode.unwrap_or(old);
    if uid.is_none() && gid.is_none() && mode == old {
        return Ok(false);
    }
    if compare {
        return Ok(true);
    }
    let mut changed = false;
    let mut now = metadata.mode();
    if uid.is_some() || gid.is_some() {
        caller.check()?;
        std::os::unix::fs::chown(path, uid, gid)
            .map_err(|e| system(&e, "change the owner or the group of", path))?;
        changed = true;
        now = fs::symlink_metadata(path)
            .map_err(|e| system(&e, "examine", path).after_change(true))?
            .mode();
    }
    if now & bits != mode {
        let full = (now & 0o7777 & !bits) | mode;
        caller.check().map_err(|f| f.after_change(changed))?;
        fs::set_permissions(path, fs::Permissions::from_mode(full))
            .map_err(|e| system(&e, "change the mode of", path).after_change(changed))?;
        changed = true;
    }
    Ok(changed)
}

/// Where the content of a new file comes from.
pub(super) enum Content {
    /// The bytes of the request.
    Bytes(Vec<u8>),
    /// A file of this machine.
    File(File),
    /// The source that the calling thread reads.
    Caller,
}

/// `write` with the content of the request, or `write_from` with what
/// `from` gives.
pub(super) fn write(
    sys: &dyn System,
    mut request: WriteRequest,
    from: Option<Content>,
    caller: &Caller,
) -> Result<Written, Failure> {
    let unseen = from.is_some();
    let content = from.or_else(|| request.content.take().map(Content::Bytes));
    let request = &request;
    let (target, linked) = follow(&request.path)?;
    let old = match fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.is_file() => Some(metadata),
        Ok(metadata) => return Err(wrong_kind(&target, &metadata, "a regular file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) if e.kind() == io::ErrorKind::NotADirectory => return Err(no_directory(&target)),
        Err(e) => return Err(system(&e, "examine", &target)),
    };
    let wanted = Wanted::resolve(
        request.owner.as_deref(),
        request.group.as_deref(),
        request.mode,
    )?;
    let Some(old) = old else {
        let dir = parent(&target);
        match fs::metadata(dir) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(no_directory(&target)),
            Err(e) if missing(&e) => return Err(no_directory(&target)),
            Err(e) => return Err(system(&e, "examine", dir)),
        }
        let Some(content) = content else {
            return Err(not_found(Path::new(&request.path)));
        };
        if request.compare {
            return Ok(Written {
                changed: true,
                warnings: Vec::new(),
            });
        }
        let new = New {
            target: &target,
            old: None,
            attributes: Attributes::Directory,
            uid: wanted.uid,
            gid: wanted.gid,
            mode: wanted
                .mode
                .unwrap_or(if request.sensitive { 0o600 } else { 0o644 }),
            unseen,
            copy: false,
        };
        return new.write(sys, content, request, None, caller);
    };
    let same = match &content {
        Some(Content::Bytes(bytes)) => same_content(&target, &old, bytes, caller)?,
        Some(_) => {
            // A file that may not be read is `RCL5202` here too, before
            // the content is asked for.
            File::open(&target).map_err(|e| system(&e, "read", &target))?;
            false
        }
        None => true,
    };
    let Some(content) = content.filter(|_| !same) else {
        let changed = set_attributes(&target, &old, &wanted, 0o7777, request.compare, caller)?;
        return Ok(Written {
            changed,
            warnings: Vec::new(),
        });
    };
    if request.compare {
        return Ok(Written {
            changed: true,
            warnings: Vec::new(),
        });
    }
    let new = New {
        target: &target,
        old: Some(&old),
        attributes: Attributes::Of(&target),
        uid: wanted.uid.or(Some(old.uid())),
        gid: wanted.gid.or(Some(old.gid())),
        mode: wanted.mode.unwrap_or(old.mode() & 0o7777),
        unseen,
        copy: false,
    };
    let backup = request.backup.as_deref().map(|path| Backup {
        path,
        private: linked,
    });
    let written = new.write(sys, content, request, backup, caller)?;
    if !written.changed {
        // The reader gave the content that the target has.
        let changed = set_attributes(&target, &old, &wanted, 0o7777, false, caller)?;
        return Ok(Written { changed, ..written });
    }
    Ok(written)
}

impl Content {
    /// Writes the content to the new file at `path`, piece by piece, until
    /// its end or a stop of the call.
    fn pour(self, to: &mut File, path: &Path, caller: &Caller) -> Result<(), Failure> {
        let mut write = |piece: &[u8]| {
            caller.check()?;
            to.write_all(piece).map_err(|e| system(&e, "write", path))
        };
        match self {
            Content::Bytes(bytes) => bytes.chunks(PIECE).try_for_each(write),
            Content::File(mut from) => {
                let mut buf = vec![0; PIECE];
                loop {
                    match from.read(&mut buf) {
                        Ok(0) => return Ok(()),
                        Ok(n) => write(&buf[..n])?,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) => return Err(Failure::of_content(e)),
                    }
                }
            }
            Content::Caller => {
                let mut pieces = caller.pieces();
                loop {
                    let Some((buf, read)) = pieces.next() else {
                        caller.check()?;
                        return Err(fail(Code::FILE_ERROR, "nobody gives the content".into()));
                    };
                    match read.map_err(Failure::of_content)? {
                        0 => return Ok(()),
                        n => write(&buf[..n])?,
                    }
                    pieces.again(buf);
                }
            }
        }
    }
}

/// Whether two regular files have the same content.
fn same_files(a: &Path, b: &Path, caller: &Caller) -> Result<bool, Failure> {
    let open = |path: &Path| {
        let file = File::open(path).map_err(|e| system(&e, "read", path))?;
        let size = file.metadata().map_err(|e| system(&e, "examine", path))?;
        Ok((file, size.len()))
    };
    let ((mut a_file, a_size), (mut b_file, b_size)) = (open(a)?, open(b)?);
    if a_size != b_size {
        return Ok(false);
    }
    let (mut a_piece, mut b_piece) = (vec![0u8; PIECE], vec![0u8; PIECE]);
    let mut left = a_size;
    while left > 0 {
        caller.check()?;
        let n = usize::try_from(left).unwrap_or(PIECE).min(PIECE);
        // A file that got shorter meanwhile is another content.
        for (file, piece, path) in [
            (&mut a_file, &mut a_piece, a),
            (&mut b_file, &mut b_piece, b),
        ] {
            match file.read_exact(&mut piece[..n]) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
                Err(e) => return Err(system(&e, "read", path)),
            }
        }
        if a_piece[..n] != b_piece[..n] {
            return Ok(false);
        }
        left -= n as u64;
    }
    Ok(true)
}

/// Reads a file that exists and compares it with `content`. The file is
/// opened whatever its size is: a file that may not be read is `RCL5202`.
fn same_content(
    path: &Path,
    metadata: &Metadata,
    content: &[u8],
    caller: &Caller,
) -> Result<bool, Failure> {
    let mut file = File::open(path).map_err(|e| system(&e, "read", path))?;
    if metadata.len() != content.len() as u64 {
        return Ok(false);
    }
    let mut rest = content;
    let mut buf = vec![0u8; PIECE];
    loop {
        caller.check()?;
        let n = file.read(&mut buf).map_err(|e| system(&e, "read", path))?;
        if n == 0 {
            return Ok(rest.is_empty());
        }
        if n > rest.len() || buf[..n] != rest[..n] {
            return Ok(false);
        }
        rest = &rest[n..];
    }
}

/// A copy of the old content for `backup`.
struct Backup<'a> {
    path: &'a str,
    /// Whether the copy is for the user of the session alone, because the
    /// path of the operation is a link.
    private: bool,
}

/// Where the ACL and the extended attributes of a new file come from.
#[derive(Clone, Copy)]
enum Attributes<'a> {
    /// The directory: its default ACL, if it has one.
    Directory,
    /// Nowhere: the file has none.
    None,
    /// The file with this path.
    Of(&'a Path),
}

/// A file that takes the place of `target`.
struct New<'a> {
    target: &'a Path,
    old: Option<&'a Metadata>,
    attributes: Attributes<'a>,
    uid: Option<u32>,
    gid: Option<u32>,
    mode: u32,
    /// The content comes from a reader of the caller, so nobody compared it
    /// with that of the target yet.
    unseen: bool,
    /// Whether this is the copy for `backup`. Its mode was chosen for its
    /// ACL, its owner and its group, so a copy that cannot get them stays for
    /// the user of the session alone.
    copy: bool,
}

impl New<'_> {
    /// Writes the new file and lets it take the place of the target. If the
    /// content is `unseen` and turns out to be the one that the target has,
    /// the target stays, and nothing changed.
    fn write(
        &self,
        sys: &dyn System,
        content: Content,
        request: &WriteRequest,
        backup: Option<Backup<'_>>,
        caller: &Caller,
    ) -> Result<Written, Failure> {
        caller.check()?;
        let mut temp = Temp::create(sys, parent(self.target), self.target)?;
        self.put(&mut temp, sys, content, request, backup, caller)
            .map_err(|failure| Failure {
                untouched: temp.discard() && failure.untouched,
                ..failure
            })
    }

    /// Fills the new file `temp` and lets it take the place of the target.
    /// It is still there after a failure.
    fn put(
        &self,
        temp: &mut Temp,
        sys: &dyn System,
        content: Content,
        request: &WriteRequest,
        backup: Option<Backup<'_>>,
        caller: &Caller,
    ) -> Result<Written, Failure> {
        let target = self.target;
        let dir = parent(target);
        let step = |step: Step, temp: &Temp| before(sys, step, &temp.path, caller);

        step(Step::Content, temp).map_err(|e| system(&e, "write", &temp.path))?;
        // Whatever ends this changed nothing but the new file.
        content
            .pour(&mut temp.file, &temp.path, caller)
            .map_err(Failure::before_change)?;
        if self.unseen && self.old.is_some() && same_files(&temp.path, target, caller)? {
            return Ok(Written::default());
        }

        let kept = match self.attributes {
            Attributes::Directory => Ok(()),
            Attributes::None => step(Step::Attributes, temp).and_then(|()| kept::clear(&temp.file)),
            Attributes::Of(path) => {
                step(Step::Attributes, temp).and_then(|()| kept::keep(path, &temp.file))
            }
        };
        let private = match kept {
            Ok(()) => false,
            Err(_) if self.copy => {
                // The mode `0o600` takes every right of what is left of it.
                let _ = kept::clear(&temp.file);
                true
            }
            Err(e) => {
                return Err(system_with(
                    Code::PERMISSION_DENIED,
                    &e,
                    say!(
                        "give the ACL and the extended attributes of {} to",
                        subject(target.display())
                    ),
                    &temp.path,
                ));
            }
        };

        let owned = step(Step::Owner, temp).and_then(|()| {
            let now = temp.file.metadata()?;
            let uid = self.uid.filter(|u| *u != now.uid());
            let gid = self.gid.filter(|g| *g != now.gid());
            if uid.is_some() || gid.is_some() {
                std::os::unix::fs::fchown(&temp.file, uid, gid)?;
            }
            Ok(())
        });
        let mode = match owned {
            Ok(()) if !private => self.mode,
            Ok(()) => 0o600,
            Err(_) if self.copy => 0o600,
            Err(e) => {
                return Err(system(
                    &e,
                    "give the owner and the group of the target to",
                    &temp.path,
                ));
            }
        };

        step(Step::Mode, temp)
            .and_then(|()| temp.file.set_permissions(fs::Permissions::from_mode(mode)))
            .map_err(|e| system(&e, "change the mode of", &temp.path))?;

        if sys.selinux()
            && let Some(_) = self.old
        {
            step(Step::Label, temp)
                .and_then(|()| match sys.label(target)? {
                    // A file system such as vfat, or a mount with the option
                    // context, gives every file one label and refuses to set
                    // any, also the one that the file has.
                    Some(label) if sys.label(&temp.path)?.as_ref() != Some(&label) => {
                        sys.set_label(&temp.file, &label)
                    }
                    _ => Ok(()),
                })
                .map_err(|e| {
                    system_with(
                        Code::PERMISSION_DENIED,
                        &e,
                        say!("give the label of {} to", subject(target.display())),
                        &temp.path,
                    )
                })?;
        }

        if request.validate.is_some() {
            step(Step::Validate, temp).map_err(|e| system(&e, "validate", &temp.path))?;
            caller.validate(&temp.path)?;
        }

        step(Step::FlushFile, temp)
            .and_then(|()| flush(&temp.file))
            .map_err(|e| system(&e, "flush", &temp.path))?;

        let mut warnings = Vec::new();
        let saved = backup.is_some();
        if let (Some(backup), Some(old)) = (backup, self.old) {
            step(Step::Backup, temp).map_err(|e| system(&e, "copy", target))?;
            warnings.extend(copy(sys, target, old, &backup, caller)?);
        }

        step(Step::Rename, temp)
            .and_then(|()| fs::rename(&temp.path, target))
            .map_err(|e| {
                let failure = system(&e, "replace", target);
                Failure {
                    // The copy for `backup` is there.
                    untouched: failure.untouched && !saved,
                    ..failure
                }
            })?;
        temp.keep = true;

        // The rename was the point of success: what follows only warns.
        if self.old.is_none() {
            label_new(sys, target, &mut warnings);
        }
        if let Err(e) = sys
            .before(Step::FlushDirectory, target)
            .and_then(|()| flush_directory(dir))
            && !cannot_flush_directory(&e)
        {
            warnings.push(unflushed(dir, target, &e));
        }
        Ok(Written {
            changed: true,
            warnings,
        })
    }
}

/// Asks before a step whether the call may go on, and then `sys`.
fn before(sys: &dyn System, step: Step, path: &Path, caller: &Caller) -> io::Result<()> {
    caller.check()?;
    sys.before(step, path)
}

/// Copies the old content of `target` to `backup.path`, as a write of its
/// own: a new file next to it, flushed, then renamed. A path that is a
/// link or another kind of entry is not written through. The copy gets the
/// ACL, the owner, the group and the mode of the old file, and none of a copy
/// that is there already, so nobody can read it who could not read the old
/// file. Without the ACL its mode would say something else: the bits of the
/// group are then the mask of the ACL. It
/// never gets a bit above `0o777`: a set-user-ID program that its user wrote
/// would run with the rights of whoever the copy belongs to.
fn copy(
    sys: &dyn System,
    target: &Path,
    metadata: &Metadata,
    backup: &Backup<'_>,
    caller: &Caller,
) -> Result<Vec<Message>, Failure> {
    let path = Path::new(backup.path);
    let old = match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Some(m),
        Ok(m) => return Err(wrong_kind(path, &m, "a regular file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) if e.kind() == io::ErrorKind::NotADirectory => return Err(no_directory(path)),
        Err(e) => return Err(system(&e, "examine", path)),
    };
    // A backup that is the target itself, through a link at `path` or
    // another spelling of it, would keep no old content.
    if let Some(m) = &old
        && m.dev() == metadata.dev()
        && m.ino() == metadata.ino()
    {
        return Err(Failure::new(
            Code::INVALID_ARGUMENT,
            Progress::NotStarted,
            say!(
                "the backup {} is the file {} itself",
                subject(path.display()),
                subject(target.display())
            ),
        ));
    }
    if old.is_none() {
        match fs::metadata(parent(path)) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(no_directory(path)),
            Err(e) if missing(&e) => return Err(no_directory(path)),
            Err(e) => return Err(system(&e, "examine", parent(path))),
        }
    }
    let source = File::open(target).map_err(|e| system(&e, "read", target))?;
    // The file that is copied says who may read the copy, also if another
    // one took its place since it was examined.
    let copied = source
        .metadata()
        .map_err(|e| system(&e, "examine", target))?;
    if copied.len() != metadata.len() {
        return Err(fail(
            Code::FILE_ERROR,
            say!("{} changed while it was copied", subject(target.display())),
        ));
    }
    let new = New {
        target: path,
        old: old.as_ref(),
        attributes: if backup.private {
            Attributes::None
        } else {
            Attributes::Of(target)
        },
        uid: (!backup.private).then(|| copied.uid()),
        gid: (!backup.private).then(|| copied.gid()),
        mode: if backup.private {
            0o600
        } else {
            copied.mode() & 0o777
        },
        unseen: false,
        copy: true,
    };
    let plain = WriteRequest::default();
    new.write(sys, Content::File(source), &plain, None, caller)
        .map(|written| written.warnings)
}

/// Runs the command of `validate` with the path of the new file as its
/// last argument (operations.md, section 4.2). Its standard error is a
/// quote: it can show the content (secrets.md, section 7).
pub(super) fn validate(
    request: &WriteRequest,
    path: &Path,
    watch: &Watch<'_>,
) -> Result<(), Failure> {
    let Some(file) = path.to_str() else {
        return Err(fail(
            Code::FILE_ERROR,
            say!(
                "the path {} cannot be given to validate: it is not valid UTF-8",
                subject(path.display())
            ),
        ));
    };
    let mut argv = request.validate.clone().unwrap_or_default();
    argv.push(file.to_owned());
    let program = request.validating();
    let request = ExecRequest {
        cmd: argv,
        name: request.validator.clone(),
        without: request.without,
        ..ExecRequest::default()
    };
    let result = Local
        .exec(&request, watch, &mut |_, _| {})
        .map_err(not_started)?;
    if let Some(code) = result.stopped {
        // The outcome of a deadline and of a cancellation is unknown, as on
        // every other machine (operations.md, chapter 7).
        let message = if code == Code::CANCELED {
            say!(
                "the run was canceled before {} ended; the target is unchanged",
                program
            )
        } else {
            say!(
                "{} did not end before the deadline; the target is unchanged",
                program
            )
        };
        return Err(Failure::new(code, Progress::Unknown, message));
    }
    let how = match result.exit {
        Exit::Code(0) => return Ok(()),
        Exit::Code(n) => say!("ended with the exit code {}", n),
        Exit::Signal(n) => say!("was ended by the signal {}", n),
        Exit::Unknown => "did not report how it ended".into(),
    };
    let mut message = say!("{} refused the new file: it {}", program, how);
    let tail = tail(&result.stderr);
    if !tail.is_empty() {
        message.push(say!(": {}", tail));
    }
    Err(fail(Code::VALIDATION_FAILED, message))
}

/// The failure of a command of `validate` that did not start. A start that
/// hangs ends with the deadline or with the cancellation, and says nothing
/// about the file.
fn not_started(failure: Failure) -> Failure {
    let message = say!("the command of validate cannot run: {}", failure.message);
    match failure.code {
        Code::TIMEOUT | Code::CANCELED => Failure { message, ..failure },
        _ => fail(Code::VALIDATION_FAILED, message),
    }
}

/// The end of an output, as text.
fn tail(bytes: &[u8]) -> String {
    let start = bytes.len().saturating_sub(TAIL);
    String::from_utf8_lossy(&bytes[start..]).trim().to_owned()
}

/// Flushes a file to permanent storage. On macOS `sync_all` asks the drive
/// to write its cache with `F_FULLFSYNC`; a file system that does not have
/// that call gets `fsync`.
fn flush(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(e) if cfg!(target_vendor = "apple") && unsupported(&e) => {
            // SAFETY: the descriptor is open for the call.
            if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }
        Err(e) => Err(e),
    }
}

fn unsupported(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::EINVAL | libc::ENOTSUP | libc::ENOTTY)
    )
}

fn flush_directory(dir: &Path) -> io::Result<()> {
    flush(&File::open(dir)?)
}

/// A file system that cannot flush a directory at all.
fn cannot_flush_directory(e: &io::Error) -> bool {
    unsupported(e) || e.raw_os_error() == Some(libc::EBADF)
}

/// Names for a new entry next to `target`: hidden, with the process and a
/// number. The caller creates the entry only if nothing has the name, and
/// takes the next name otherwise. The numbers start at the nanoseconds of
/// the clock, so that writes at the same time seldom try the same name.
fn temp_names(dir: &Path, target: &Path) -> impl Iterator<Item = PathBuf> {
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    (0..).map(move |i: u32| temp_name(dir, target, start.wrapping_add(i)))
}

fn temp_name(dir: &Path, target: &Path, n: u32) -> PathBuf {
    let base = target.file_name().map_or(&[][..], OsStrExt::as_bytes);
    // Keep the name under the limit of 255 bytes. A name that is cut in the
    // middle of a character is no text, and the file systems of macOS refuse
    // it.
    let mut end = base.len().min(200);
    while end < base.len() && end > 0 && base[end] & 0xc0 == 0x80 {
        end -= 1;
    }
    let base = &base[..end];
    let mut name = b".".to_vec();
    name.extend_from_slice(base);
    name.extend_from_slice(format!(".rcl{}.{n}", std::process::id()).as_bytes());
    dir.join(OsString::from_vec(name))
}

/// The new file of a write. It is removed when it is dropped, unless it
/// took the place of the target.
struct Temp {
    path: PathBuf,
    file: File,
    keep: bool,
}

impl Temp {
    fn create(sys: &dyn System, dir: &Path, target: &Path) -> Result<Temp, Failure> {
        for path in temp_names(dir, target) {
            sys.before(Step::Create, &path)
                .map_err(|e| system(&e, "create a file next to", target))?;
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => {
                    return Ok(Temp {
                        path,
                        file,
                        keep: false,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(system(&e, "create a file next to", target)),
            }
        }
        unreachable!("the names do not end")
    }

    /// Removes the new file now, and gives whether it is gone.
    fn discard(&mut self) -> bool {
        self.keep = fs::remove_file(&self.path).is_ok();
        self.keep
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// `create` (operations.md, section 5.2): a new file next to the path,
/// with its content, owner, group and mode, flushed, and then a hard link
/// to the path, which gets the label of the policy. The new file is removed
/// under its own name after the link, and after a failure.
pub(super) fn create(
    sys: &dyn System,
    request: CreateRequest,
    caller: &Caller,
) -> Result<Created, Failure> {
    let path = Path::new(&request.path);
    if let Some(content) = existing(path)? {
        return Ok(Created::Exists(content));
    }
    if in_no_directory(&request.path) {
        return Err(no_directory(path));
    }
    let dir = parent(path);
    match fs::metadata(dir) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(no_directory(path)),
        Err(e) if missing(&e) => return Err(no_directory(path)),
        Err(e) => return Err(system(&e, "examine", dir)),
    }
    let wanted = Wanted::resolve(
        request.owner.as_deref(),
        request.group.as_deref(),
        Some(request.mode),
    )?;
    caller.check()?;
    let mut temp = Temp::create(sys, dir, path)?;
    let step = |step: Step, temp: &Temp| before(sys, step, &temp.path, caller);

    step(Step::Content, &temp)
        .and_then(|()| temp.file.write_all(&request.content))
        .map_err(|e| system(&e, "write", &temp.path))?;

    step(Step::Owner, &temp)
        .and_then(|()| {
            let now = temp.file.metadata()?;
            let uid = wanted.uid.filter(|u| *u != now.uid());
            let gid = wanted.gid.filter(|g| *g != now.gid());
            if uid.is_some() || gid.is_some() {
                std::os::unix::fs::fchown(&temp.file, uid, gid)?;
            }
            Ok(())
        })
        .map_err(|e| system(&e, "give the owner and the group to", &temp.path))?;

    step(Step::Mode, &temp)
        .and_then(|()| {
            temp.file
                .set_permissions(fs::Permissions::from_mode(request.mode))
        })
        .map_err(|e| system(&e, "change the mode of", &temp.path))?;

    step(Step::FlushFile, &temp)
        .and_then(|()| flush(&temp.file))
        .map_err(|e| system(&e, "flush", &temp.path))?;

    match step(Step::Link, &temp).and_then(|()| fs::hard_link(&temp.path, path)) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            drop(temp);
            // Another run made the file first: its value counts.
            return match existing(path)? {
                Some(content) => Ok(Created::Exists(content)),
                None => Err(fail(
                    Code::FILE_ERROR,
                    say!(
                        "{} was removed while it was created",
                        subject(path.display())
                    ),
                )),
            };
        }
        Err(e) => return Err(system(&e, "link a new file to", path)),
    }
    drop(temp);
    let mut warnings = Vec::new();
    label_new(sys, path, &mut warnings);
    if let Err(e) = sys
        .before(Step::FlushDirectory, path)
        .and_then(|()| flush_directory(dir))
        && !cannot_flush_directory(&e)
    {
        warnings.push(unflushed(dir, path, &e));
    }
    Ok(Created::New {
        content: request.content,
        warnings,
    })
}

/// The content of the regular file at `path`, through a symbolic link, or
/// `None` if nothing has the path.
fn existing(path: &Path) -> Result<Option<Vec<u8>>, Failure> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotADirectory => return Err(no_directory(path)),
        Err(e) => return Err(system(&e, "examine", path)),
    };
    let found = if metadata.file_type().is_symlink() {
        // A link that leads nowhere is a link, not a file.
        fs::metadata(path).map_err(|_| wrong_kind(path, &metadata, "a regular file"))?
    } else {
        metadata
    };
    if !found.is_file() {
        return Err(wrong_kind(path, &found, "a regular file"));
    }
    fs::read(path)
        .map(Some)
        .map_err(|e| system(&e, "read", path))
}

/// The path without the slashes at its end, which would make the system
/// follow a link there; `/` stays.
fn bare(path: &str) -> &str {
    let entry = path.trim_end_matches('/');
    if entry.is_empty() { path } else { entry }
}

pub(super) fn directory(
    sys: &dyn System,
    request: &DirectoryRequest,
    caller: &Caller,
) -> Result<Written, Failure> {
    let path = Path::new(bare(&request.path));
    let wanted = Wanted::resolve(
        request.owner.as_deref(),
        request.group.as_deref(),
        request.mode,
    )?;
    let bits = request.mode_bits();
    match existing_directory(path, &wanted, bits, caller)? {
        Some(changed) => Ok(changed.into()),
        None => create_directory(sys, path, &wanted, bits, caller),
    }
}

/// Gives the directory at `path` its owner, its group and its mode, and says
/// whether that changed something. `None` if nothing has the path.
fn existing_directory(
    path: &Path,
    wanted: &Wanted,
    bits: u32,
    caller: &Caller,
) -> Result<Option<bool>, Failure> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            set_attributes(path, &metadata, wanted, bits, false, caller).map(Some)
        }
        Ok(metadata) => Err(wrong_kind(path, &metadata, "a directory")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotADirectory => Err(file_on_the_way(path)),
        Err(e) => Err(system(&e, "examine", path)),
    }
}

/// Creates the directory `dir` and those on the way that do not exist, and
/// notes in `done` when it created one. Another writer can create the same
/// directories at the same time.
fn create_way(sys: &dyn System, dir: &Path, done: &mut Written, caller: &Caller) -> io::Result<()> {
    let mut create = |dir: &Path| match caller
        .check()
        .map_err(io::Error::from)
        .and_then(|()| fs::create_dir(dir))
    {
        Ok(()) => {
            done.changed = true;
            label_new(sys, dir, &mut done.warnings);
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        Err(e) => Err(e),
    };
    // Up to the first directory that can be created, and down again.
    let mut missing = Vec::new();
    for up in dir.ancestors() {
        if up.is_dir() {
            break;
        }
        match create(up) {
            Ok(()) => break,
            Err(e) if e.kind() == io::ErrorKind::NotFound => missing.push(up),
            Err(e) => return Err(e),
        }
    }
    missing.into_iter().rev().try_for_each(create)
}

fn file_on_the_way(path: &Path) -> Failure {
    fail(
        Code::WRONG_FILE_KIND,
        say!(
            "something on the way to {} is not a directory",
            subject(path.display())
        ),
    )
}

/// Creates a directory and those on the way. The directory itself is
/// created so that only the user of the session can use it, then gets its
/// owner and group, then its mode. Each new directory gets its label at
/// once: if a later step fails, the next try finds the directory, and does
/// not label one that exists.
fn create_directory(
    sys: &dyn System,
    path: &Path,
    wanted: &Wanted,
    bits: u32,
    caller: &Caller,
) -> Result<Written, Failure> {
    let dir = parent(path);
    let mut done = Written::default();
    create_way(sys, dir, &mut done, caller).map_err(|e| {
        match e.kind() {
            io::ErrorKind::NotADirectory | io::ErrorKind::AlreadyExists => file_on_the_way(path),
            _ => system(&e, "create", dir),
        }
        .after_change(done.changed)
    })?;
    caller.check().map_err(|f| f.after_change(done.changed))?;
    if let Err(e) = DirBuilder::new().mode(0o700).create(path) {
        // Another writer made something at the path since the look.
        if e.kind() == io::ErrorKind::AlreadyExists {
            let found = existing_directory(path, wanted, bits, caller)
                .map_err(|f| f.after_change(done.changed))?;
            if let Some(set) = found {
                done.changed |= set;
                return Ok(done);
            }
        }
        return Err(match e.kind() {
            io::ErrorKind::NotADirectory => file_on_the_way(path),
            _ => system(&e, "create", path),
        }
        .after_change(done.changed));
    }
    done.changed = true;
    label_new(sys, path, &mut done.warnings);
    let metadata =
        fs::symlink_metadata(path).map_err(|e| system(&e, "examine", path).after_change(true))?;
    let wanted = Wanted {
        mode: Some(wanted.mode.unwrap_or(0o755)),
        ..*wanted
    };
    set_attributes(path, &metadata, &wanted, bits, false, caller)
        .map_err(|f| f.after_change(true))?;
    Ok(done)
}

pub(super) fn remove(path: &str, removal: Removal, caller: &Caller) -> Result<bool, Failure> {
    let p = match removal {
        Removal::File => Path::new(path),
        Removal::Directory => Path::new(bare(path)),
    };
    let metadata = match fs::symlink_metadata(p) {
        Ok(metadata) => metadata,
        Err(e) if missing(&e) => return Ok(false),
        Err(e) => return Err(system(&e, "examine", p)),
    };
    let kind = kind_of(&metadata);
    caller.check()?;
    let removed = match (removal, kind) {
        (Removal::File, FileKind::File | FileKind::Link) => fs::remove_file(p),
        (Removal::File, _) => return Err(wrong_kind(p, &metadata, "a file or a link")),
        (Removal::Directory, FileKind::Directory) => fs::remove_dir(p),
        (Removal::Directory, _) => return Err(wrong_kind(p, &metadata, "a directory")),
    };
    match removed {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Err(fail(
            Code::FILE_ERROR,
            say!("the directory {} is not empty", subject(path)),
        )),
        Err(e) => Err(system(&e, "remove", p)),
    }
}

pub(super) fn link(
    sys: &dyn System,
    path: &str,
    to: &str,
    caller: &Caller,
) -> Result<Written, Failure> {
    let p = Path::new(path);
    match fs::symlink_metadata(p) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let now = fs::read_link(p).map_err(|e| system(&e, "read the link", p))?;
            if now.as_os_str().as_bytes() == to.as_bytes() {
                return Ok(false.into());
            }
            caller.check()?;
            replace_link(p, to, caller)?;
        }
        Ok(metadata) => return Err(wrong_kind(p, &metadata, "a symbolic link")),
        Err(e) if e.kind() == io::ErrorKind::NotFound && in_no_directory(path) => {
            return Err(no_directory(p));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            caller.check()?;
            std::os::unix::fs::symlink(to, p).map_err(|e| {
                if missing(&e) || !parent(p).is_dir() {
                    no_directory(p)
                } else {
                    system(&e, "create the link", p)
                }
            })?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotADirectory => return Err(no_directory(p)),
        Err(e) => return Err(system(&e, "examine", p)),
    }
    let mut done = Written::from(true);
    label_new(sys, p, &mut done.warnings);
    Ok(done)
}

/// Makes a new link next to `path` and renames it over the old one, so
/// that the path always names a link.
fn replace_link(path: &Path, to: &str, caller: &Caller) -> Result<(), Failure> {
    let dir = parent(path);
    for temp in temp_names(dir, path) {
        match std::os::unix::fs::symlink(to, &temp) {
            Ok(()) => {
                let renamed = caller.check().map_err(io::Error::from);
                return renamed.and_then(|()| fs::rename(&temp, path)).map_err(|e| {
                    let _ = fs::remove_file(&temp);
                    system(&e, "replace the link", path)
                });
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(system(&e, "create a link next to", path)),
        }
    }
    unreachable!("the names do not end")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only an error of the start itself says that the command failed.
    #[test]
    fn a_command_of_validate_that_does_not_start() {
        for (code, progress, want) in [
            (Code::TIMEOUT, Progress::Unknown, Code::TIMEOUT),
            (Code::CANCELED, Progress::Unknown, Code::CANCELED),
            (
                Code::PROGRAM_NOT_FOUND,
                Progress::Completed,
                Code::VALIDATION_FAILED,
            ),
        ] {
            let failure = not_started(Failure::new(code, progress, "why"));
            assert_eq!((failure.code, failure.progress), (want, progress), "{code}");
            let text = "the command of validate cannot run: why";
            assert_eq!(failure.message.to_string(), text);
        }
    }
}

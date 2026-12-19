//! Fetches and verifies the pinned files of the Runcil specification.
//!
//! A repository of Runcil pins one commit of the specification in the file
//! `spec.lock` at its root, with the SHA-256 of every file that it takes. The
//! files are in the directory `rnclang/` next to it, which git ignores
//! (design/architecture.md, section 2.3). This crate is the only code that
//! reads the lock and fills the directory. It runs `curl` to download an
//! archive of the commit, `tar` to unpack it, and `git ls-remote` to resolve
//! a tag or a branch. While it works it holds a lock on the file
//! `rnclang.lock` and uses the directories `rnclang.new/` and `rnclang.old/`
//! next to `rnclang/`.
//!
//! Environment variables:
//!
//! - `RUNCIL_SPEC_DIR`: a directory with the files, used as it is and not
//!   verified;
//! - `RUNCIL_SPEC_CACHE`: the cache of archives. Without it the cache is
//!   `$XDG_CACHE_HOME/rnclang/spec/` or `~/.cache/rnclang/spec/`;
//! - `RUNCIL_OFFLINE=1` or `CARGO_NET_OFFLINE=true`: nothing is downloaded.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

/// The name of the lock file at the root of a repository.
pub const LOCK: &str = "spec.lock";

/// The name of the directory with the files, at the root of a repository.
pub const DIR: &str = "rnclang";

/// The file in [`DIR`] that holds the commit of the files. It is written
/// last, and nothing trusts it.
const PIN: &str = ".pin";

/// The first line of a lock that [`update`] writes.
const COMMENT: &str =
    "# The pinned data of the specification. Written by `cargo xtask spec update`.";

/// The repository of a new lock.
const REPOSITORY: &str = "https://github.com/rnclang/rnclang";

/// The directories that a new lock takes.
const TAKE: [&str; 4] = ["spec", "std", "conformance", "examples"];

/// An error, as a text for a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// The result of the functions of this crate.
pub type Result<T> = std::result::Result<T, Error>;

fn io_error(path: &Path, e: &io::Error) -> Error {
    Error(format!("{}: {e}", path.display()))
}

/// The content of `spec.lock`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    /// The address of the specification repository.
    pub repository: String,
    /// The pinned commit, 40 lowercase hexadecimal digits.
    pub commit: String,
    /// The directories of the repository that are taken.
    pub take: Vec<String>,
    /// The SHA-256 of every file, in lowercase hexadecimal, by its path in
    /// the repository.
    pub files: BTreeMap<String, String>,
}

impl Lock {
    /// Reads `spec.lock` in `root`.
    pub fn read(root: &Path) -> Result<Lock> {
        let path = root.join(LOCK);
        let text = fs::read_to_string(&path).map_err(|e| io_error(&path, &e))?;
        Lock::parse(&text).map_err(|e| Error(format!("{}: {e}", path.display())))
    }

    /// Parses the text of a lock. Lines that start with `#` and empty lines
    /// are comments.
    pub fn parse(text: &str) -> Result<Lock> {
        let mut repository = None;
        let mut commit = None;
        let mut take = None;
        let mut files = BTreeMap::new();
        let mut last: Option<&str> = None;
        for (i, line) in text.lines().enumerate() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let at = |msg: String| Error(format!("line {}: {msg}", i + 1));
            let (key, rest) = line.split_once(' ').unwrap_or((line, ""));
            match key {
                "repository" if repository.is_none() => {
                    if rest.is_empty() || rest.contains(char::is_whitespace) {
                        return Err(at(format!("{rest:?} is not an address")));
                    }
                    repository = Some(rest.to_owned());
                }
                "commit" if commit.is_none() => {
                    if !is_hex(rest, 40) {
                        return Err(at(format!(
                            "{rest:?} is not a commit of 40 hexadecimal digits"
                        )));
                    }
                    commit = Some(rest.to_owned());
                }
                "take" if take.is_none() => {
                    let dirs: Vec<String> = rest.split(' ').map(str::to_owned).collect();
                    if let Some(d) = dirs.iter().find(|d| !is_name(d)) {
                        return Err(at(format!("{d:?} is not the name of a directory")));
                    }
                    take = Some(dirs);
                }
                "file" => {
                    let (digest, path) = rest.split_once(' ').unwrap_or((rest, ""));
                    if !is_hex(digest, 64) {
                        return Err(at(format!(
                            "{digest:?} is not a SHA-256 of 64 hexadecimal digits"
                        )));
                    }
                    check_path(path).map_err(at)?;
                    if last.is_some_and(|l| l >= path) {
                        return Err(at(format!(
                            "{path} is not after {}: the files are sorted by path, each once",
                            last.unwrap_or_default()
                        )));
                    }
                    last = Some(path);
                    files.insert(path.to_owned(), digest.to_owned());
                }
                "repository" | "commit" | "take" => {
                    return Err(at(format!("a second line {key}")));
                }
                _ => return Err(at(format!("unknown entry {key:?}"))),
            }
        }
        let missing = |key: &str| Error(format!("no line {key}"));
        let lock = Lock {
            repository: repository.ok_or_else(|| missing("repository"))?,
            commit: commit.ok_or_else(|| missing("commit"))?,
            take: take.ok_or_else(|| missing("take"))?,
            files,
        };
        if let Some(path) = lock.files.keys().find(|p| !lock.takes(p)) {
            return Err(Error(format!("{path} is in no directory of the line take")));
        }
        Ok(lock)
    }

    /// Whether `path` is in a directory that the lock takes.
    fn takes(&self, path: &str) -> bool {
        let top = path.split('/').next().unwrap_or_default();
        self.take.iter().any(|d| d == top)
    }

    /// The address of the archive of the pinned commit.
    fn archive_url(&self) -> String {
        format!("{}/archive/{}.tar.gz", self.repository, self.commit)
    }
}

impl fmt::Display for Lock {
    /// Writes the lock as [`update`] writes it into `spec.lock`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{COMMENT}")?;
        writeln!(f, "repository {}", self.repository)?;
        writeln!(f, "commit {}", self.commit)?;
        writeln!(f, "take {}", self.take.join(" "))?;
        for (path, digest) in &self.files {
            writeln!(f, "file {digest} {path}")?;
        }
        Ok(())
    }
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s.contains(['/', '\\'])
        && !s.contains(char::is_whitespace)
}

/// Refuses a path that a lock cannot hold: one with a space or `..`, an
/// absolute one, and one with an empty part.
fn check_path(path: &str) -> std::result::Result<(), String> {
    if path.is_empty()
        || path.contains(char::is_whitespace)
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(format!(
            "{path:?} is not a path of a lock: a path is relative and has no space, no empty part and no `..`"
        ));
    }
    Ok(())
}

/// The SHA-256 of a file in lowercase hexadecimal.
fn hash_file(path: &Path) -> io::Result<String> {
    let digest = Sha256::digest(fs::read(path)?);
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

/// The SHA-256 of every file under `dir`, by its path from `dir` with `/`
/// between the parts and `prefix` before them. An entry that is neither a
/// file nor a directory, or whose name is not UTF-8, is an error.
fn hash_tree(dir: &Path, prefix: &str, out: &mut BTreeMap<String, String>) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|e| io_error(dir, &e))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_error(dir, &e))?;
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(Error(format!("{}: the name is not UTF-8", path.display())));
        };
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let kind = entry.file_type().map_err(|e| io_error(&path, &e))?;
        if kind.is_dir() {
            hash_tree(&path, &rel, out)?;
        } else if kind.is_file() {
            let digest = hash_file(&path).map_err(|e| io_error(&path, &e))?;
            out.insert(rel, digest);
        } else {
            return Err(Error(format!(
                "{}: not a file and not a directory",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Whether `dir` holds every file of the lock with its digest and no other
/// file, apart from the pin.
fn complete(dir: &Path, lock: &Lock) -> bool {
    let mut files = BTreeMap::new();
    if hash_tree(dir, "", &mut files).is_err() {
        return false;
    }
    files.remove(PIN);
    files == lock.files
}

/// Removes a directory with what it holds, or a file. A path that does not
/// exist is no error.
fn remove(path: &Path) -> Result<()> {
    let result = match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => Err(e),
    };
    result.map_err(|e| io_error(path, &e))
}

/// Removes every entry under `dir` whose path is not in `keep`, and the
/// directories that are empty after that.
fn prune(dir: &Path, prefix: &str, keep: &BTreeMap<String, String>) -> Result<()> {
    let entries = fs::read_dir(dir).map_err(|e| io_error(dir, &e))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_error(dir, &e))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let kind = entry.file_type().map_err(|e| io_error(&path, &e))?;
        if kind.is_dir() {
            prune(&path, &rel, keep)?;
            let empty = fs::read_dir(&path)
                .map_err(|e| io_error(&path, &e))?
                .next()
                .is_none();
            if empty {
                fs::remove_dir(&path).map_err(|e| io_error(&path, &e))?;
            }
        } else if !keep.contains_key(&rel) {
            fs::remove_file(&path).map_err(|e| io_error(&path, &e))?;
        }
    }
    Ok(())
}

/// The directory of the files in a root, while this process holds the
/// exclusive lock on `rnclang.lock` next to it.
///
/// The files are unpacked into `rnclang.new/`, and a swap puts that
/// directory in the place of `rnclang/`: one rename cannot replace a
/// directory that has files. A process that dies leaves at most
/// `rnclang.new/` or `rnclang.old/`, and the next one cleans up first.
struct Work {
    dir: PathBuf,
    new: PathBuf,
    old: PathBuf,
    /// The open lock file. Closing it releases the lock.
    _lock: fs::File,
}

impl Work {
    /// Takes the lock in `root`, and waits while another process holds it.
    fn lock(root: &Path) -> Result<Work> {
        let path = root.join(format!("{DIR}.lock"));
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| io_error(&path, &e))?;
        file.lock().map_err(|e| io_error(&path, &e))?;
        let work = Work {
            dir: root.join(DIR),
            new: root.join(format!("{DIR}.new")),
            old: root.join(format!("{DIR}.old")),
            _lock: file,
        };
        work.clean()?;
        Ok(work)
    }

    /// Cleans up after a process that died or a swap that failed. Without
    /// `rnclang/`, the swap stopped between its two renames, and
    /// `rnclang.old/` goes back in its place, to be verified as usual. Then
    /// `rnclang.new/` and `rnclang.old/` are removed.
    fn clean(&self) -> Result<()> {
        if fs::symlink_metadata(&self.dir).is_err() && fs::symlink_metadata(&self.old).is_ok() {
            fs::rename(&self.old, &self.dir).map_err(|e| io_error(&self.old, &e))?;
        }
        remove(&self.new)?;
        remove(&self.old)
    }

    /// Unpacks the archive into `rnclang.new/`, without its top directory.
    /// An archive that `tar` cannot read is removed from the cache.
    fn unpack(&self, archive: &Path) -> Result<()> {
        fs::create_dir(&self.new).map_err(|e| io_error(&self.new, &e))?;
        run(Command::new("tar")
            .arg("-xzf")
            .arg(archive)
            .arg("-C")
            .arg(&self.new)
            .arg("--strip-components=1"))
        .map_err(|e| {
            let _ = fs::remove_file(archive);
            Error(format!("{}: {e}", archive.display()))
        })
        .map(drop)
    }

    /// Keeps only the files of the lock in `rnclang.new/`, verifies each, and
    /// writes the pin.
    fn keep(&self, lock: &Lock) -> Result<()> {
        prune(&self.new, "", &lock.files)?;
        for (path, want) in &lock.files {
            let file = self.new.join(path);
            let is_file = fs::symlink_metadata(&file).is_ok_and(|m| m.is_file());
            if !is_file {
                return Err(Error(format!(
                    "{path}: the archive of commit {} has no such file",
                    lock.commit
                )));
            }
            let got = hash_file(&file).map_err(|e| io_error(&file, &e))?;
            if got != *want {
                return Err(Error(format!(
                    "{path}: the archive of commit {} has the SHA-256 {got}, {LOCK} has {want}",
                    lock.commit
                )));
            }
        }
        let pin = self.new.join(PIN);
        fs::write(&pin, format!("{}\n", lock.commit)).map_err(|e| io_error(&pin, &e))
    }

    /// Puts `rnclang.new/` in the place of `rnclang/`.
    fn swap(&self) -> Result<()> {
        if fs::symlink_metadata(&self.dir).is_ok() {
            fs::rename(&self.dir, &self.old).map_err(|e| io_error(&self.dir, &e))?;
        }
        fs::rename(&self.new, &self.dir).map_err(|e| io_error(&self.dir, &e))?;
        remove(&self.old)
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        // What cannot be cleaned up now, the next call cleans up.
        let _ = self.clean();
    }
}

/// Creates `<dir>/<prefix><pid>-<n><suffix>` with `create`, which fails if
/// the path exists, for the first `n` that is free.
fn create_new(
    dir: &Path,
    prefix: &str,
    suffix: &str,
    create: impl Fn(&Path) -> io::Result<()>,
) -> Result<PathBuf> {
    let pid = std::process::id();
    let mut last = None;
    for n in 0..1000 {
        let path = dir.join(format!("{prefix}{pid}-{n}{suffix}"));
        match create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = Some(path),
            Err(e) => return Err(io_error(&path, &e)),
        }
    }
    Err(Error(format!(
        "{}: no free name after 1000 tries",
        last.unwrap_or_else(|| dir.to_path_buf()).display()
    )))
}

/// Runs a program. A failure is an error with its standard error.
fn run(cmd: &mut Command) -> Result<String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd
        .output()
        .map_err(|e| Error(format!("{program} cannot be started: {e}")))?;
    if !out.status.success() {
        return Err(Error(format!(
            "{program} failed with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn var(name: &str) -> Option<OsString> {
    std::env::var_os(name).filter(|v| !v.is_empty())
}

fn offline() -> bool {
    var("RUNCIL_OFFLINE").is_some_and(|v| v == "1")
        || var("CARGO_NET_OFFLINE").is_some_and(|v| v == "true")
}

/// The directory of `RUNCIL_SPEC_DIR`, if it is set.
fn override_dir() -> Option<PathBuf> {
    var("RUNCIL_SPEC_DIR").map(PathBuf::from)
}

/// The cache of archives.
fn cache_dir() -> Result<PathBuf> {
    if let Some(dir) = var("RUNCIL_SPEC_CACHE") {
        return Ok(dir.into());
    }
    if let Some(dir) = var("XDG_CACHE_HOME") {
        return Ok(PathBuf::from(dir).join("rnclang/spec"));
    }
    if let Some(home) = var("HOME") {
        return Ok(PathBuf::from(home).join(".cache/rnclang/spec"));
    }
    Err(Error(
        "no cache for the archives of the specification: set RUNCIL_SPEC_CACHE".to_owned(),
    ))
}

/// The archive of the pinned commit in the cache. It is downloaded if the
/// cache does not have it.
fn archive(lock: &Lock) -> Result<PathBuf> {
    let cache = cache_dir()?;
    let path = cache.join(format!("{}.tar.gz", lock.commit));
    if path.is_file() {
        return Ok(path);
    }
    let url = lock.archive_url();
    if offline() {
        return Err(Error(format!(
            "the specification at commit {} is needed, the cache {} does not have it, and downloads are off (RUNCIL_OFFLINE or CARGO_NET_OFFLINE). Download {url} into the cache as {}.tar.gz, or set RUNCIL_SPEC_DIR to a directory with the files of the specification",
            lock.commit,
            cache.display(),
            lock.commit
        )));
    }
    download(lock, &cache, &path)?;
    Ok(path)
}

/// The archive of the pinned commit, downloaded again into the cache. The
/// copy in the cache is not used: nothing verifies the archive of a commit
/// before a lock lists its files.
fn fresh_archive(lock: &Lock) -> Result<PathBuf> {
    let cache = cache_dir()?;
    let path = cache.join(format!("{}.tar.gz", lock.commit));
    if offline() {
        return Err(Error(format!(
            "{LOCK} is written from a new download of {}, and downloads are off (RUNCIL_OFFLINE or CARGO_NET_OFFLINE)",
            lock.archive_url()
        )));
    }
    download(lock, &cache, &path)?;
    Ok(path)
}

/// Downloads the archive of the pinned commit into `path` in the cache.
fn download(lock: &Lock, cache: &Path, path: &Path) -> Result<()> {
    let url = lock.archive_url();
    fs::create_dir_all(cache).map_err(|e| io_error(cache, &e))?;
    // Each download goes to a file of its own, and a rename puts it in
    // place, so two processes never see half an archive.
    let part = create_new(cache, &format!("{}.tar.gz.", lock.commit), ".part", |p| {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(p)
            .map(drop)
    })?;
    let got = run(Command::new("curl")
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--retry", "3", "--output"])
        .arg(&part)
        .arg(&url));
    if let Err(e) = got {
        let _ = fs::remove_file(&part);
        return Err(Error(format!("cannot download {url}: {e}")));
    }
    fs::rename(&part, path).map_err(|e| io_error(path, &e))
}

/// Writes `spec.lock` into a new file next to it, which then takes its place
/// with a rename, so that a failed write leaves the old lock as it was. The
/// caller holds the lock of [`Work`].
fn write_lock(root: &Path, lock: &Lock) -> Result<()> {
    let path = root.join(LOCK);
    let new = root.join(format!("{LOCK}.new"));
    // A file left by a process that died.
    remove(&new)?;
    let result = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&new)
        .and_then(|mut file| {
            io::Write::write_all(&mut file, lock.to_string().as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&new, &path));
    result.map_err(|e| {
        let _ = fs::remove_file(&new);
        io_error(&path, &e)
    })
}

/// Returns the directory with the files of the specification for the
/// repository at `root`, and fetches them if they are not complete.
///
/// If `RUNCIL_SPEC_DIR` is set, that directory is returned as it is, with a
/// warning on the standard error. Otherwise the files of `rnclang/` are
/// hashed. If every file of the lock is there with its digest and no other
/// file is (`.pin` aside), nothing else happens. If not, the archive of the
/// commit is taken from the cache, or downloaded into it, and the directory
/// is made again from it. A file that the archive does not have, or has with
/// another digest, is an error that names the file, and the archive is
/// removed from the cache.
///
/// The work, from the reading of `spec.lock` on, holds an exclusive lock on
/// `rnclang.lock`, so a second process waits and then finds the files
/// complete. A complete directory is never written.
pub fn ensure(root: &Path) -> Result<PathBuf> {
    if let Some(dir) = override_dir() {
        eprintln!(
            "warning: RUNCIL_SPEC_DIR is set: {} is used as it is, and its files are not verified against {LOCK}",
            dir.display()
        );
        return Ok(dir);
    }
    let work = Work::lock(root)?;
    let lock = Lock::read(root)?;
    if complete(&work.dir, &lock) {
        return Ok(work.dir.clone());
    }
    let archive = archive(&lock)?;
    work.unpack(&archive)?;
    work.keep(&lock).inspect_err(|_| {
        let _ = fs::remove_file(&archive);
    })?;
    work.swap()?;
    Ok(work.dir.clone())
}

/// The root of the repository: the first directory with `spec.lock` from
/// `CARGO_MANIFEST_DIR`, or from the current directory, upward.
fn find_root() -> Result<PathBuf> {
    let start = match var("CARGO_MANIFEST_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            std::env::current_dir().map_err(|e| Error(format!("the current directory: {e}")))?
        }
    };
    start
        .ancestors()
        .find(|dir| dir.join(LOCK).is_file())
        .map(Path::to_path_buf)
        .ok_or_else(|| Error(format!("no {LOCK} in {} or above", start.display())))
}

/// Returns the directory with the files of the specification, for a build
/// script.
///
/// It finds the root of the repository from `CARGO_MANIFEST_DIR`, tells
/// cargo to run the script again when `spec.lock`, `RUNCIL_SPEC_DIR` or a
/// file below `rnclang/` changes, or with `RUNCIL_SPEC_DIR` a file below its
/// directory, and calls [`ensure`].
///
/// # Panics
///
/// If [`ensure`] fails, with its error, so that the build fails.
pub fn for_build() -> PathBuf {
    let root = find_root().unwrap_or_else(|e| panic!("{e}"));
    println!("cargo:rerun-if-changed={}", root.join(LOCK).display());
    println!(
        "cargo:rerun-if-changed={}",
        root.join(DIR).join(PIN).display()
    );
    // Cargo runs the script again after a file below `rnclang/` is edited
    // or deleted, and `ensure` restores it. A complete directory is never
    // written, so the script does not run again and again.
    println!("cargo:rerun-if-changed={}", root.join(DIR).display());
    println!("cargo:rerun-if-env-changed=RUNCIL_SPEC_DIR");
    if let Some(dir) = override_dir() {
        // Cargo then also notices a file edited below the directory.
        println!("cargo:rerun-if-changed={}", dir.display());
        println!(
            "cargo:warning=RUNCIL_SPEC_DIR is set: {} is used as it is, and its files are not verified against {LOCK}",
            dir.display()
        );
    }
    ensure(&root).unwrap_or_else(|e| panic!("{e}"))
}

/// Returns the directory with the files of the specification, for a test.
///
/// It finds the root of the repository from `CARGO_MANIFEST_DIR`, or from
/// the current directory, and calls [`ensure`].
///
/// # Panics
///
/// If [`ensure`] fails, with its error, so that the test fails.
pub fn dir() -> PathBuf {
    let root = find_root().unwrap_or_else(|e| panic!("{e}"));
    ensure(&root).unwrap_or_else(|e| panic!("{e}"))
}

/// The files of the directories `take` of an unpacked archive, as the lines
/// of a lock.
fn files_of(tree: &Path, lock: &Lock) -> Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    for top in &lock.take {
        let dir = tree.join(top);
        if !dir.is_dir() {
            return Err(Error(format!(
                "the archive of commit {} has no directory {top}",
                lock.commit
            )));
        }
        hash_tree(&dir, top, &mut files)?;
    }
    if let Some(e) = files.keys().find_map(|p| check_path(p).err()) {
        return Err(Error(format!("the archive of commit {}: {e}", lock.commit)));
    }
    Ok(files)
}

/// The lines that tell what changed from the files of `old` to those of
/// `new`, one for each file that was added, changed or removed.
fn changes(old: &BTreeMap<String, String>, new: &BTreeMap<String, String>) -> Vec<String> {
    let mut lines = Vec::new();
    for (path, digest) in new {
        match old.get(path) {
            None => lines.push(format!("added    {path}")),
            Some(d) if d != digest => lines.push(format!("changed  {path}")),
            Some(_) => {}
        }
    }
    for path in old.keys().filter(|p| !new.contains_key(*p)) {
        lines.push(format!("removed  {path}"));
    }
    lines
}

/// Resolves a tag or a branch of the repository to a commit with
/// `git ls-remote`. A full commit id is taken as it is.
fn resolve(repository: &str, name: &str) -> Result<String> {
    if name.len() == 40 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(name.to_ascii_lowercase());
    }
    if offline() {
        return Err(Error(format!(
            "{name} cannot be resolved: downloads are off (RUNCIL_OFFLINE or CARGO_NET_OFFLINE). Give a full commit id"
        )));
    }
    // An annotated tag names its commit in the peeled line `^{}`. A tag
    // wins over a branch of the same name, as it does in git.
    let wanted = [
        format!("refs/tags/{name}^{{}}"),
        format!("refs/tags/{name}"),
        format!("refs/heads/{name}"),
    ];
    let text = run(Command::new("git")
        .args(["ls-remote", repository])
        .args(&wanted))?;
    let refs: BTreeMap<&str, &str> = text
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(id, r)| (r, id))
        .collect();
    wanted
        .iter()
        .find_map(|r| refs.get(r.as_str()))
        .map(|id| (*id).to_owned())
        .ok_or_else(|| {
            Error(format!(
                "{repository} has no tag and no branch {name}; give a tag, a branch or a full commit id"
            ))
        })
}

/// Pins another commit of the specification.
///
/// It resolves `name`, a tag, a branch or a full commit id, downloads the
/// archive of the commit, writes `spec.lock` with every file of the
/// directories that the lock takes, and fills `rnclang/`. It prints the old
/// and the new commit, the address that compares them, and the files that
/// were added, changed and removed. Without `spec.lock` it writes a new one
/// for the repository of the specification. The archive is always
/// downloaded again: the copy in the cache is not used for a new lock.
pub fn update(root: &Path, name: &str) -> Result<()> {
    let work = Work::lock(root)?;
    let old = if root.join(LOCK).exists() {
        Some(Lock::read(root)?)
    } else {
        None
    };
    let (repository, take) = match &old {
        Some(lock) => (lock.repository.clone(), lock.take.clone()),
        None => (REPOSITORY.to_owned(), TAKE.map(str::to_owned).to_vec()),
    };
    let commit = resolve(&repository, name)?;
    let mut lock = Lock {
        repository,
        commit,
        take,
        files: BTreeMap::new(),
    };
    let archive = fresh_archive(&lock)?;
    work.unpack(&archive)?;
    lock.files = files_of(&work.new, &lock)?;
    work.keep(&lock)?;
    // The lock first: if the swap fails, the next `ensure` fills the
    // directory from the archive in the cache.
    write_lock(root, &lock)?;
    work.swap()?;
    drop(work);

    let empty = BTreeMap::new();
    match &old {
        Some(o) => {
            println!("{LOCK}: commit {} -> {}", o.commit, lock.commit);
            println!("{}/compare/{}...{}", lock.repository, o.commit, lock.commit);
        }
        None => println!("{LOCK}: new, commit {}", lock.commit),
    }
    let lines = changes(old.as_ref().map_or(&empty, |o| &o.files), &lock.files);
    if lines.is_empty() {
        println!("no file changed");
    }
    for line in lines {
        println!("{line}");
    }
    Ok(())
}

/// Builds the lock again from the archive of the pinned commit and fails if
/// it differs from `spec.lock`. The error names the files that differ, and
/// the archive is removed from the cache.
pub fn check(root: &Path) -> Result<()> {
    let work = Work::lock(root)?;
    let path = root.join(LOCK);
    let text = fs::read_to_string(&path).map_err(|e| io_error(&path, &e))?;
    let lock = Lock::parse(&text).map_err(|e| Error(format!("{}: {e}", path.display())))?;
    let archive = archive(&lock)?;
    work.unpack(&archive)?;
    let fresh = Lock {
        files: files_of(&work.new, &lock)?,
        ..lock.clone()
    };
    drop(work);
    if fresh.to_string() == text {
        return Ok(());
    }
    // The archive in the cache can be the wrong part. Without it the next
    // command downloads it again.
    let _ = fs::remove_file(&archive);
    let mut lines = changes(&lock.files, &fresh.files);
    if lines.is_empty() {
        lines.push(
            "the text differs from the text that `cargo xtask spec update` writes".to_owned(),
        );
    }
    Err(Error(format!(
        "{LOCK} differs from the archive of commit {}, which is removed from the cache; run `cargo xtask spec update {}` to write the lock again:\n{}",
        lock.commit,
        lock.commit,
        lines.join("\n")
    )))
}

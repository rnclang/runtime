//! The machine of the program (design/runtime.md, sections 4.2 and 5).
//!
//! A process is started without a shell and without a terminal. The runtime
//! searches `PATH` itself, in the environment that the process gets, as
//! operations.md, section 3.1, requires. The process leads a new process
//! group. Two threads read its standard output and standard error to their
//! ends; a third writes its input, if there is one, and closes the pipe.
//! When the deadline of the execution passes, the process group gets
//! `SIGKILL`, and the call gives what was read until then.

use std::ffi::{CString, OsStr, OsString};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use super::{ExecRequest, ExecResult, Exit, Failure, FileInfo, FileKind, Machine, Progress};
use crate::clock::Watch;
use crate::diag::Code;

/// The machine that runs the program.
#[derive(Clone, Copy, Debug, Default)]
pub struct Local;

impl Local {
    /// The local machine.
    pub fn new() -> Local {
        Local
    }
}

fn not_found(message: String) -> Failure {
    Failure::new(Code::PROGRAM_NOT_FOUND, Progress::NotStarted, message)
}

fn start_failed(message: String) -> Failure {
    Failure::new(Code::START_FAILED, Progress::NotStarted, message)
}

/// Whether the engine may execute the regular file at `path`.
fn executable(path: &Path) -> bool {
    if !path.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid C string that lives for the call, and access(2)
    // only reads it.
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

/// Finds the program of `name`: a path if it contains `/`, relative to the
/// working directory of the process; otherwise the first directory of
/// `path` that holds a regular file with this name that may be executed.
/// An entry of `path` that is empty or not absolute is skipped.
fn find_program(name: &str, path: Option<&OsStr>, workdir: &Path) -> Result<PathBuf, Failure> {
    if name.contains('/') {
        let program = workdir.join(name);
        return if program.symlink_metadata().is_ok() {
            Ok(program)
        } else {
            Err(not_found(format!("{name} does not exist")))
        };
    }
    if let Some(path) = path {
        for dir in std::env::split_paths(path) {
            if !dir.is_absolute() {
                continue;
            }
            let candidate = dir.join(name);
            if executable(&candidate) {
                return Ok(candidate);
            }
        }
    }
    Err(not_found(format!("no program {name} in PATH")))
}

fn read_all(
    mut source: impl Read + Send + 'static,
) -> thread::JoinHandle<std::io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        source.read_to_end(&mut buf).map(|_| buf)
    })
}

/// A native caller can leave SIGPIPE at its default disposition. On Darwin
/// the signal can reach a different thread. Suppress it on this pipe.
#[cfg(target_vendor = "apple")]
fn suppress_sigpipe(pipe: &ChildStdin) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the pipe stays open for the call and the flag takes an int.
    if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETNOSIGPIPE, 1) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Linux directs SIGPIPE to the writing thread. Block it on the dedicated
/// input thread alone. Any pending signal is discarded when the thread exits.
#[cfg(not(target_vendor = "apple"))]
fn suppress_sigpipe(_pipe: &ChildStdin) -> std::io::Result<()> {
    let mut blocked = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigemptyset initializes the set before either call reads it.
    // pthread_sigmask accepts a null pointer for the previous mask.
    unsafe {
        if libc::sigemptyset(blocked.as_mut_ptr()) != 0
            || libc::sigaddset(blocked.as_mut_ptr(), libc::SIGPIPE) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let rc = libc::pthread_sigmask(libc::SIG_BLOCK, blocked.as_ptr(), std::ptr::null_mut());
        if rc != 0 {
            return Err(std::io::Error::from_raw_os_error(rc));
        }
    }
    Ok(())
}

fn write_input(mut pipe: ChildStdin, data: &[u8]) -> std::io::Result<()> {
    suppress_sigpipe(&pipe)?;
    match pipe.write_all(data) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

/// Waits for the child. If the deadline of `watch` passes first, sends
/// `SIGKILL` to its process group, waits for it, and gives `RCL5003` with
/// its status.
fn wait(mut child: Child, watch: &Watch<'_>) -> (std::io::Result<ExitStatus>, Option<Code>) {
    if watch.deadline.is_none() {
        return (child.wait(), None);
    }
    let group = libc::pid_t::try_from(child.id()).unwrap_or(libc::pid_t::MAX);
    let (done, ended) = mpsc::channel();
    let waiter = thread::spawn(move || {
        let status = child.wait();
        let _ = done.send(());
        status
    });
    let mut stopped = None;
    loop {
        let left = u64::try_from(watch.remaining().unwrap_or(0)).unwrap_or(0);
        match ended.recv_timeout(Duration::from_nanos(left)) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
            // The clock of the watch decides, not the timer of the channel.
            Err(RecvTimeoutError::Timeout) if !watch.passed() => {}
            Err(RecvTimeoutError::Timeout) => {
                // SAFETY: kill(2) takes plain integers and touches no
                // memory of this process. The child leads its own process
                // group; if it ended a moment ago, the signal reaches the
                // rest of the group or no process.
                unsafe { libc::kill(-group, libc::SIGKILL) };
                stopped = Some(Code::TIMEOUT);
                break;
            }
        }
    }
    let status = waiter
        .join()
        .unwrap_or_else(|_| Err(std::io::Error::other("the waiting thread failed")));
    (status, stopped)
}

impl Machine for Local {
    fn name(&self) -> &str {
        "local"
    }

    fn stat(&self, path: &str) -> Result<Option<FileInfo>, Failure> {
        // A trailing slash would make the system follow the final link.
        // Leave the original spelling in the result and in diagnostics.
        let entry = path.trim_end_matches('/');
        let entry = if entry.is_empty() && !path.is_empty() {
            "/"
        } else {
            entry
        };
        let metadata = match std::fs::symlink_metadata(entry) {
            Ok(metadata) => metadata,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(e) => {
                return Err(Failure::new(
                    Code::OPERATION_FAILED,
                    Progress::NotStarted,
                    format!("cannot examine {path}: {e}"),
                ));
            }
        };
        let kind = if metadata.is_file() {
            FileKind::File
        } else if metadata.is_dir() {
            FileKind::Directory
        } else if metadata.is_symlink() {
            FileKind::Link
        } else {
            FileKind::Other
        };
        Ok(Some(FileInfo {
            name: entry.rsplit('/').next().unwrap_or_default().to_owned(),
            path: path.to_owned(),
            kind,
            size: if metadata.is_file() {
                metadata.len()
            } else {
                0
            },
            modified: metadata.mtime(),
            mode: metadata.mode() & 0o7777,
        }))
    }

    fn exec(&self, request: &ExecRequest, watch: &Watch<'_>) -> Result<ExecResult, Failure> {
        let Some(name) = request.cmd.first() else {
            return Err(not_found("the command is empty".to_owned()));
        };
        let workdir = match &request.workdir {
            Some(dir) => PathBuf::from(dir),
            None => std::env::current_dir()
                .map_err(|e| start_failed(format!("the working directory is not usable: {e}")))?,
        };
        if !workdir.metadata().is_ok_and(|m| m.is_dir()) {
            return Err(start_failed(format!(
                "the working directory {} does not exist or is not a directory",
                workdir.display()
            )));
        }
        let path: Option<OsString> = match request.env.iter().rev().find(|(k, _)| k == "PATH") {
            Some((_, v)) => Some(v.into()),
            None => std::env::var_os("PATH"),
        };
        let program = find_program(name, path.as_deref(), &workdir)?;

        let mut command = Command::new(&program);
        command
            .arg0(name)
            .args(&request.cmd[1..])
            .envs(request.env.iter().map(|(k, v)| (k, v)))
            .current_dir(&workdir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = command.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => not_found(format!("{name}: {e}")),
            _ => start_failed(format!("{name} cannot be started: {e}")),
        })?;

        let input = child.stdin.take().and_then(|pipe| {
            if request.stdin.is_empty() {
                return None;
            }
            let data = request.stdin.clone();
            Some(thread::spawn(move || write_input(pipe, &data)))
        });
        let stdout = child.stdout.take().map(read_all);
        let stderr = child.stderr.take().map(read_all);

        let (status, stopped) = wait(child, watch);
        let collect = |h: Option<thread::JoinHandle<std::io::Result<Vec<u8>>>>| match h {
            Some(h) => h.join().unwrap_or_else(|_| Ok(Vec::new())),
            None => Ok(Vec::new()),
        };
        let stdout = collect(stdout);
        let stderr = collect(stderr);
        if let Some(h) = input {
            h.join()
                .unwrap_or_else(|_| Err(std::io::Error::other("the input thread failed")))
                .map_err(|e| {
                    Failure::new(
                        Code::OPERATION_FAILED,
                        Progress::Unknown,
                        format!("the input of {name} could not be written: {e}"),
                    )
                })?;
        }
        let lost = |e: std::io::Error| {
            Failure::new(
                Code::OPERATION_FAILED,
                Progress::Unknown,
                format!("the output of {name} could not be read: {e}"),
            )
        };
        let status = status.map_err(lost)?;
        let stdout = stdout.map_err(lost)?;
        let stderr = stderr.map_err(lost)?;
        let exit = match (status.code(), status.signal()) {
            (Some(code), _) => Exit::Code(code),
            (None, Some(signal)) => Exit::Signal(signal),
            (None, None) => {
                return Err(Failure::new(
                    Code::OPERATION_FAILED,
                    Progress::Unknown,
                    format!("{name} ended without an exit code or a signal"),
                ));
            }
        };
        Ok(ExecResult {
            exit,
            stdout,
            stderr,
            stopped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_describes_the_entry_and_preserves_the_path() {
        let path = "./Cargo.toml";
        let info = Local.stat(path).unwrap().unwrap();
        let meta = std::fs::metadata(path).unwrap();
        assert_eq!(info.path, path);
        assert_eq!(info.name, "Cargo.toml");
        assert_eq!(info.kind, FileKind::File);
        assert_eq!(info.size, meta.len());
        assert_eq!(info.mode, meta.mode() & 0o7777);
        assert_eq!(info.modified, meta.mtime());
        assert_eq!(Local.stat("Cargo.toml/child").unwrap(), None);
        let dir = Local.stat("src/").unwrap().unwrap();
        assert_eq!(dir.name, "src");
        assert_eq!(dir.path, "src/");
        assert_eq!(dir.kind, FileKind::Directory);
        assert_eq!(dir.size, 0);
        assert_eq!(Local.stat("/").unwrap().unwrap().kind, FileKind::Directory);
    }

    #[test]
    fn the_search_skips_relative_and_empty_entries() {
        let path = OsString::from(":relative/bin:/bin:/usr/bin");
        let found = find_program("sh", Some(&path), Path::new("/")).unwrap();
        assert!(found.is_absolute(), "{}", found.display());
        assert!(find_program("sh", Some(OsStr::new("::bin")), Path::new("/")).is_err());
        assert!(find_program("sh", None, Path::new("/")).is_err());
    }

    #[test]
    fn a_path_is_relative_to_the_working_directory() {
        let found = find_program("./sh", None, Path::new("/bin")).unwrap();
        assert_eq!(found, Path::new("/bin/./sh"));
        let err = find_program("./no-such-program", None, Path::new("/bin")).unwrap_err();
        assert_eq!(err.code, Code::PROGRAM_NOT_FOUND);
    }
}

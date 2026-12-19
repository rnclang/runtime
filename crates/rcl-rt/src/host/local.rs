//! The machine of the program (design/runtime.md, sections 4.2 and 5).
//!
//! A process is started without a shell and without a terminal. The runtime
//! searches `PATH` itself, in the environment that the process gets, as
//! operations.md, section 3.1, requires. The process leads a new process
//! group. Two threads read its standard output and standard error to their
//! ends; a third writes its input, if there is one, and closes the pipe.

use std::ffi::{CString, OsStr, OsString};
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use super::{ExecRequest, ExecResult, Exit, Failure, Machine, Progress};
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

impl Machine for Local {
    fn name(&self) -> &str {
        "local"
    }

    fn exec(&self, request: &ExecRequest) -> Result<ExecResult, Failure> {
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

        let input = child.stdin.take().map(|mut pipe| {
            let data = request.stdin.clone();
            thread::spawn(move || {
                // A process that ends without reading its input is not a
                // failure, so an error of the write is dropped. Dropping the
                // pipe closes it.
                if !data.is_empty() {
                    let _ = pipe.write_all(&data);
                }
            })
        });
        let stdout = child.stdout.take().map(read_all);
        let stderr = child.stderr.take().map(read_all);

        let status = child.wait();
        let collect = |h: Option<thread::JoinHandle<std::io::Result<Vec<u8>>>>| match h {
            Some(h) => h.join().unwrap_or_else(|_| Ok(Vec::new())),
            None => Ok(Vec::new()),
        };
        let stdout = collect(stdout);
        let stderr = collect(stderr);
        if let Some(h) = input {
            let _ = h.join();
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
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

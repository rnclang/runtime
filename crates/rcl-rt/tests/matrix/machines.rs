//! The machines of the matrix, and how a test opens one.

use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rcl_rt::clock::{Clock, SystemClock, Watch};
use rcl_rt::host::local::Local;
use rcl_rt::host::local::spawn::Spawn;
use rcl_rt::host::posix::{Posix, Transport};
use rcl_rt::host::ssh::{Driver, Settings, Verify};
use rcl_rt::host::sudo::Sudo;
use rcl_rt::host::{
    ExecRequest, ExecResult, Failure, FileInfo, Keep, Machine, Source, Stream, WriteRequest,
    Written,
};
use zeroize::Zeroizing;

use crate::on::{On, SECOND};

/// A machine that a test can use.
pub struct Opened {
    pub machine: Box<dyn Machine>,
    /// The same machine as root, for what the user of the test cannot
    /// prepare. A machine whose user is root has none.
    pub root: Option<Box<dyn Machine>>,
    /// What the test removes on this host at its end.
    pub dir: Option<Dir>,
}

/// A directory of this host, removed at the end.
pub struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rcl-matrix-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs a rule on a machine, or says why this host cannot. A machine that
/// `RCL_TEST_MACHINES` names has to be there, so that a job of CI cannot
/// skip what it is for. That holds for its kept processes too.
pub fn check(name: &str, rule: &str, test: fn(&On)) {
    match open(name) {
        Ok(opened) => test(&On::new(opened, rule)),
        Err(why) => {
            let required = std::env::var("RCL_TEST_MACHINES").unwrap_or_default();
            let plain = name.strip_prefix("kept_").unwrap_or(name);
            let required = required.split(' ').any(|m| m == name || m == plain);
            assert!(!required, "RCL_TEST_MACHINES asks for {name}: {why}");
            eprintln!("skipped: {why}");
        }
    }
}

fn open(name: &str) -> Result<Opened, String> {
    if let Some(name) = name.strip_prefix("kept_") {
        let mut opened = open(name)?;
        opened.machine = Box::new(Keeping(opened.machine));
        return Ok(opened);
    }
    match name {
        "local" => Ok(Opened {
            machine: Box::new(Local),
            root: root_of(Arc::new(Spawn::new()), "RCL_TEST_SUDO_PASSWORD").ok(),
            dir: None,
        }),
        "dash" | "bash" | "busybox" => shell(name),
        "sudo" => Ok(Opened {
            machine: root_of(Arc::new(Spawn::new()), "RCL_TEST_SUDO_PASSWORD")?,
            root: None,
            dir: None,
        }),
        "ssh" => server("RCL_TEST_SSH_PORT", false),
        "ssh_sudo" => server("RCL_TEST_SSH_PORT", true),
        "alpine" => server("RCL_TEST_SSH_ALPINE_PORT", false),
        "alpine_sudo" => server("RCL_TEST_SSH_ALPINE_PORT", true),
        _ => unreachable!("{name} is not a machine of the matrix"),
    }
}

/// A machine whose processes outlive their connection, as `exec` asks for it
/// in a session that waits for its machine. A process with an input does
/// not.
struct Keeping(Box<dyn Machine>);

impl Machine for Keeping {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn exec(
        &self,
        request: &ExecRequest,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        let mut request = request.clone();
        request.keep = request.stdin.is_empty().then_some(Keep {
            hold: Duration::from_secs(60),
            private: false,
        });
        self.0.exec(&request, watch, output)
    }

    fn exec_from(
        &self,
        request: &ExecRequest,
        input: Source<'static>,
        watch: &Watch<'_>,
        output: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        self.0.exec_from(request, input, watch, output)
    }

    fn stat(&self, path: &str, watch: &Watch<'_>) -> Result<Option<FileInfo>, Failure> {
        self.0.stat(path, watch)
    }

    fn read<'w>(
        &self,
        path: &str,
        watch: &Watch<'w>,
    ) -> Result<Box<dyn Read + Send + 'w>, Failure> {
        self.0.read(path, watch)
    }

    fn write(&self, request: &WriteRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        self.0.write(request, watch)
    }
}

fn variable(name: &str) -> Result<String, String> {
    std::env::var(name).map_err(|_| format!("{name} is not set"))
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// The scripts of `posix` with `program` as `sh`. Where the host has
/// `setsid`, the shell does not lead a process group, as under `sudo`, and
/// has to start itself again; over `ssh` it leads one.
fn shell(program: &str) -> Result<Opened, String> {
    let path = which(program).ok_or_else(|| format!("this host has no {program}"))?;
    let dir = Dir::new();
    std::os::unix::fs::symlink(path, dir.0.join("sh")).unwrap();
    let search = format!(
        "{}:{}",
        dir.0.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let transport = Spawn::new()
        .leader(which("setsid").is_none())
        .env("PATH", &search);
    Ok(Opened {
        machine: Box::new(Posix::new(program, Arc::new(transport))),
        root: None,
        dir: Some(dir),
    })
}

/// The machine of `below` as root, with the password in the variable
/// `password`.
fn root_of(below: Arc<dyn Transport>, password: &str) -> Result<Box<dyn Machine>, String> {
    let password = variable(password)?;
    let sudo = Sudo::new(
        below,
        "root",
        Some(password.as_bytes()),
        Duration::from_secs(30),
    )
    .unwrap();
    let clock = SystemClock::new();
    sudo.test(&watch(&clock, 30)).expect("sudo refuses root");
    Ok(Box::new(Posix::new("sudo", Arc::new(sudo))))
}

/// The server of `tests/ssh/start.sh` or `tests/ssh/vm.sh` whose port is in
/// the variable `port`, as the user `rcl` or as root.
fn server(port: &str, sudo: bool) -> Result<Opened, String> {
    let port = variable(port)?;
    let host = variable("RCL_TEST_SSH_HOST").unwrap_or_else(|_| "127.0.0.1".to_owned());
    let keys = PathBuf::from(variable("RCL_TEST_SSH_KEYS")?);
    let dir = Dir::new();
    let mut settings = Settings::new(&host, "rcl", dir.0.join("known_hosts"));
    settings.port = port.parse().expect("the port of a server");
    settings.identity = Some(Zeroizing::new(fs::read(keys.join("id_ed25519")).unwrap()));
    settings.verify = Verify::New;
    settings.connect_timeout = Duration::from_secs(30);
    let clock = SystemClock::new();
    let connection = Driver::new()
        .open_once(&settings, None, &watch(&clock, 60))
        .expect("the server does not take the connection");
    let root = root_of(Arc::new(connection.clone()), "RCL_TEST_SSH_PASSWORD")?;
    let (machine, root) = if sudo {
        (root, None)
    } else {
        let user: Box<dyn Machine> = Box::new(Posix::new("ssh", Arc::new(connection)));
        (user, Some(root))
    };
    Ok(Opened {
        machine,
        root,
        dir: Some(dir),
    })
}

/// A watch whose deadline is in `seconds` seconds.
pub fn watch(clock: &SystemClock, seconds: i64) -> Watch<'_> {
    Watch {
        clock,
        deadline: Some(clock.elapsed() + seconds * SECOND),
    }
}

//! The session type `ssh`: a machine reached over SSH, version 2
//! (sessions.md, section 4.2; design/runtime.md, section 4.4).
//!
//! [`Connection`] is a [`Transport`](super::posix::Transport) of `posix`:
//! each call of the machine opens one channel on the connection and runs
//! the fixed command of `posix` there. The machine itself is
//! [`Posix`](super::posix::Posix) over the connection, and `sudo` over `ssh`
//! is [`Sudo`](super::sudo::Sudo) over it. The network operations open
//! their connections from the machine through a channel of the same
//! connection. Nothing else in the runtime knows SSH.
//!
//! The protocol is the crate `russh` with `ring`. It is the only part of
//! the runtime that uses `tokio`: a [`Driver`] runs one single-thread
//! runtime on a background thread, which starts when the first connection
//! opens. The engine stays blocking. A call sends a task to that thread and
//! waits for it. A task of each channel keeps its output until the calling
//! thread takes it, so one channel that nobody reads does not hold up the
//! others.
//!
//! [`Driver::open_once`] makes one try to open a connection. The engine makes
//! the tries and the waits between them (design/runtime.md, section 13.18):
//! only a machine that cannot be reached, `RCL5301`, leads to another try,
//! because nothing was done before the login. A try has the limit
//! `connectTimeout` and covers the connection, the check of the key of the
//! machine, the login, and the name of the kernel that `uname -s` prints
//! (sessions.md, sections 4.2 and 6.3). A try through another connection
//! that reaches no machine asks the machine of that connection whether it
//! is still there: if not, that connection is lost, `RCL5304`, and the
//! engine opens it again.
//!
//! The key of the machine is checked against `hostKey`, or against the file
//! of known hosts, which [`known`] reads and writes. The login tries the
//! key, then the agent, then the password, and nothing else. A failure is
//! mapped to its code by its kind, never by the text of an error.

mod channel;
pub mod known;
mod login;
mod stream;

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use russh::client;
use tokio::time::error::Elapsed;
use zeroize::Zeroizing;

use super::posix::POLL;
use super::{Failure, Progress};
use crate::clock::Watch;
use crate::diag::Code;
use crate::message::{Message, Say, public};
use crate::say;

/// How long the machine that another connection goes through has to answer
/// when that connection could not be opened in time.
const ANSWER: Duration = Duration::from_secs(5);

/// How a machine that the file of known hosts does not name is treated
/// (the setting `verify`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Verify {
    /// `"known"`: only a machine whose key the file has is accepted.
    #[default]
    Known,
    /// `"new"`: a machine that the file does not name is accepted too, and
    /// its key is added to the file.
    New,
}

/// The settings of an `ssh` session (contracts/ssh.yaml), as the engine
/// evaluated them. `via` is not here: it is an open connection, which
/// [`Driver::open_once`] takes.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The name or the address of the machine.
    pub host: String,
    /// The port, 22 by default.
    pub port: u16,
    /// The user on the machine.
    pub user: String,
    /// A private key, as text in the OpenSSH or the PEM format.
    pub identity: Option<Zeroizing<Vec<u8>>>,
    /// The passphrase of the key.
    pub passphrase: Option<Zeroizing<Vec<u8>>>,
    /// The password of the user.
    pub password: Option<Zeroizing<Vec<u8>>>,
    /// Whether the SSH agent of the environment of the engine is used.
    pub agent: bool,
    /// The socket of that agent: `SSH_AUTH_SOCK` of the environment of the
    /// engine, see [`agent_socket`].
    pub agent_socket: Option<PathBuf>,
    /// How a machine that the file of known hosts does not name is treated.
    pub verify: Verify,
    /// The file of known hosts: the setting `knownHosts`, or
    /// [`default_known_hosts`].
    pub known_hosts: PathBuf,
    /// The public key of the machine, as a key type and the key in base64.
    /// With it, the file of known hosts is neither read nor written.
    pub host_key: Option<String>,
    /// The limit of each try to reach the machine, log in and read its
    /// system.
    pub connect_timeout: Duration,
    /// The time between two checks of an idle connection; zero turns them
    /// off. After three checks without an answer the connection is lost.
    pub keep_alive: Duration,
}

impl Settings {
    /// The settings for `user` on `host`, with the defaults of the contract
    /// and no way to log in.
    pub fn new(host: &str, user: &str, known_hosts: PathBuf) -> Settings {
        Settings {
            host: host.to_owned(),
            port: 22,
            user: user.to_owned(),
            identity: None,
            passphrase: None,
            password: None,
            agent: false,
            agent_socket: None,
            verify: Verify::Known,
            known_hosts,
            host_key: None,
            connect_timeout: Duration::from_secs(30),
            keep_alive: Duration::from_secs(30),
        }
    }
}

/// The file of known hosts of the user who runs the engine:
/// `$HOME/.ssh/known_hosts`, or `None` without `HOME`.
pub fn default_known_hosts() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".ssh/known_hosts"))
}

/// The socket of the SSH agent of the environment of the engine:
/// `SSH_AUTH_SOCK`, or `None` if it is not set.
pub fn agent_socket() -> Option<PathBuf> {
    std::env::var_os("SSH_AUTH_SOCK")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// The background thread of `tokio`, for every connection of a run.
///
/// The engine keeps one driver for a run and passes it where a session is
/// opened. The thread starts with the first connection and ends when the
/// driver and its last connection are gone.
#[derive(Default)]
pub struct Driver {
    background: Mutex<Option<Arc<Background>>>,
    /// Writes to files of known hosts happen one after the other in the
    /// program.
    known: Arc<Mutex<()>>,
}

impl std::fmt::Debug for Driver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Driver").finish_non_exhaustive()
    }
}

/// The thread that runs the single-thread runtime of `tokio`.
struct Background {
    handle: tokio::runtime::Handle,
    stop: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Background {
    fn start() -> Result<Background, Failure> {
        let failed = |e: std::io::Error| {
            Failure::new(
                Code::OPERATION_FAILED,
                Progress::NotStarted,
                say!("the thread of the SSH connections cannot be started: {}", e),
            )
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .map_err(failed)?;
        let handle = runtime.handle().clone();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let thread = thread::Builder::new()
            .name("rcl-ssh".to_owned())
            .spawn(move || {
                runtime.block_on(async {
                    let _ = stopped.await;
                });
                // A lookup of a name runs on a thread of the runtime and
                // cannot be ended; the program does not wait for it.
                runtime.shutdown_timeout(Duration::from_secs(1));
            })
            .map_err(failed)?;
        Ok(Background {
            handle,
            stop: Mutex::new(Some(stop)),
            thread: Mutex::new(Some(thread)),
        })
    }
}

impl Background {
    /// Whether this is the thread of the connections, which cannot wait for
    /// itself.
    fn is_current(&self) -> bool {
        let thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner);
        let id = thread.as_ref().map(|thread| thread.thread().id());
        id == Some(thread::current().id())
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        if let Some(stop) = self
            .stop
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = stop.send(());
        }
        let thread = self
            .thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(thread) = thread
            && thread.thread().id() != thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

impl Driver {
    /// A driver whose thread has not started.
    pub fn new() -> Driver {
        Driver::default()
    }

    fn background(&self) -> Result<Arc<Background>, Failure> {
        let mut slot = self
            .background
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(background) = &*slot {
            return Ok(Arc::clone(background));
        }
        let background = Arc::new(Background::start()?);
        *slot = Some(Arc::clone(&background));
        Ok(background)
    }

    /// One try to open a connection to the machine of `settings`, through
    /// the connection `via` if it is given (sessions.md, sections 4.2 and
    /// 6.3; design/runtime.md, section 4.4): within `connectTimeout` and the
    /// deadline of `watch`. `RCL5301` is the failure that the engine may try
    /// again. `RCL5304` says that the connection `via` is lost.
    pub fn open_once(
        &self,
        settings: &Settings,
        via: Option<&Connection>,
        watch: &Watch<'_>,
    ) -> Result<Connection, Failure> {
        let target = Arc::new(login::Target::new(settings, &self.known)?);
        let background = self.background()?;
        self.attempt(&background, &target, via, watch)
    }

    /// One try to open a connection, within `connectTimeout` and the
    /// deadline of `watch`.
    fn attempt(
        &self,
        background: &Arc<Background>,
        target: &Arc<login::Target>,
        via: Option<&Connection>,
        watch: &Watch<'_>,
    ) -> Result<Connection, Failure> {
        let limit = target.connect_timeout;
        let cut = watch
            .remaining()
            .map(|n| Duration::from_nanos(u64::try_from(n).unwrap_or(0)))
            .is_some_and(|left| left < limit);
        let span = watch.remaining().map_or(limit, |n| {
            limit.min(Duration::from_nanos(u64::try_from(n).unwrap_or(0)))
        });
        let (sender, receiver) = mpsc::channel();
        let task = {
            let target = Arc::clone(target);
            let via = via.map(|c| Arc::clone(&c.open));
            background.handle.spawn(async move {
                let result = tokio::time::timeout(span, login::attempt(target, via.clone())).await;
                let lost = match &via {
                    Some(via) if !cut => via.lost(&result).await,
                    _ => false,
                };
                let _ = sender.send((result, lost));
            })
        };
        let result = loop {
            if let Some(code) = watch.stop() {
                task.abort();
                return Err(match code {
                    Code::CANCELED => canceled(&target.label()),
                    _ => timed_out(&target.label()),
                });
            }
            match receiver.recv_timeout(POLL) {
                Ok(result) => break result,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Failure::new(
                        Code::OPERATION_FAILED,
                        Progress::NotStarted,
                        "the thread of the SSH connections ended",
                    ));
                }
            }
        };
        let (handle, kernel) = match result {
            (_, true) => {
                let via = via.map(|c| c.open.label.clone()).unwrap_or_default();
                return Err(Failure::new(
                    Code::CONNECTION_LOST,
                    Progress::NotStarted,
                    say!(
                        "the machine {} cannot be reached through {}: the connection to {} was lost",
                        public(target.label()),
                        public(&via),
                        public(&via)
                    ),
                ));
            }
            (Ok(opened), _) => opened?,
            (Err(_), _) if cut => return Err(timed_out(&target.label())),
            (Err(_), _) => {
                return Err(Failure::new(
                    Code::HOST_UNREACHABLE,
                    Progress::NotStarted,
                    say!(
                        "the machine {} does not answer: no login within {}s",
                        public(target.label()),
                        public(limit.as_secs_f64())
                    ),
                ));
            }
        };
        Ok(Connection {
            open: Arc::new(Open {
                leaving: Arc::default(),
                background: Arc::clone(background),
                handle: Some(handle),
                label: target.label(),
                kernel,
                limit,
            }),
        })
    }
}

/// An open connection to a machine. It is a transport of `posix`, and
/// clones share the connection. The connection closes when the last clone
/// is gone.
#[derive(Clone)]
pub struct Connection {
    open: Arc<Open>,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("machine", &self.open.label)
            .field("kernel", &self.open.kernel)
            .finish_non_exhaustive()
    }
}

struct Open {
    background: Arc<Background>,
    leaving: Arc<Leaving>,
    /// Taken when the connection closes.
    handle: Option<client::Handle<login::Client>>,
    /// The machine for messages: the host, and the port if it is not 22.
    label: String,
    kernel: String,
    /// `connectTimeout`: the limit of the opening of a channel.
    limit: Duration,
}

impl Open {
    fn handle(&self) -> &client::Handle<login::Client> {
        self.handle
            .as_ref()
            .expect("the handle stays until the connection is dropped")
    }

    /// Whether this connection is lost, after a try to open another one
    /// through it ended with `result` (design/runtime.md, section 13.18).
    /// After a try that did not end in time, only an answer of the machine
    /// tells: a connection whose other side is gone stays open.
    async fn lost<T>(&self, result: &Result<Result<T, Failure>, Elapsed>) -> bool {
        match result {
            Ok(Ok(_)) => return false,
            Ok(Err(failure)) if failure.code != Code::HOST_UNREACHABLE => return false,
            Ok(Err(_)) => {}
            Err(_) => {
                let limit = ANSWER.min(self.limit);
                let answer = tokio::time::timeout(limit, self.handle().send_ping()).await;
                if !matches!(answer, Ok(Ok(()))) {
                    return true;
                }
            }
        }
        // A ping ends also when the connection does.
        self.handle().is_closed()
    }
}

/// How long a connection that closes waits for its last commands.
const LEAVE: Duration = Duration::from_secs(2);

/// The channels of a connection whose commands are about to end.
#[derive(Default)]
struct Leaving(Mutex<Vec<channel::Closed>>);

impl Leaving {
    fn add(&self, closed: channel::Closed) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|closed| !*closed.borrow());
        all.push(closed);
    }

    /// Waits until the commands have ended, [`LEAVE`] at most.
    fn wait(&self) -> impl Future<Output = ()> + Send + use<> {
        let all = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        async move {
            let ends = async {
                for mut closed in all {
                    let _ = closed.wait_for(|closed| *closed).await;
                }
            };
            let _ = tokio::time::timeout(LEAVE, ends).await;
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };
        // A command that has just got its last word loses it if the
        // connection closes at once: the server drops what it has not given
        // on. The program can end right after this, and it does not wait for
        // the task below, so this thread waits.
        let wait = self.leaving.wait();
        let wait = match self.background.is_current() {
            true => Some(wait),
            false => {
                self.background.handle.block_on(wait);
                None
            }
        };
        // The task ends the connection politely; if the runtime stops
        // first, the socket closes anyway.
        self.background.handle.spawn(async move {
            if let Some(wait) = wait {
                wait.await;
            }
            let _ = handle
                .disconnect(russh::Disconnect::ByApplication, "", "en")
                .await;
        });
    }
}

impl Connection {
    /// The name of the kernel of the machine, as `uname -s` printed it when
    /// the connection opened, such as `Linux` or `Darwin`.
    pub fn kernel(&self) -> &str {
        &self.open.kernel
    }

    /// Whether the connection has ended: it was lost, or the machine closed
    /// it.
    pub fn is_closed(&self) -> bool {
        self.open.handle().is_closed()
    }
}

fn canceled(machine: &str) -> Failure {
    Failure::new(
        Code::CANCELED,
        Progress::NotStarted,
        say!(
            "the run was canceled while the connection to {} was opened",
            public(machine)
        ),
    )
}

fn timed_out(machine: &str) -> Failure {
    Failure::new(
        Code::TIMEOUT,
        Progress::NotStarted,
        say!(
            "the deadline passed while the connection to {} was opened",
            public(machine)
        ),
    )
}

/// The errors of the protocol have fixed words, numbers and names of
/// algorithms. Any other error of `russh` can quote what it is about, such
/// as a key.
impl Say for russh::Error {
    fn say(&self, message: &mut Message) {
        use russh::Error;
        match self {
            Error::IO(e) => e.say(message),
            Error::Version
            | Error::KexInit
            | Error::Kex
            | Error::NoCommonAlgo { .. }
            | Error::StrictKeyExchangeViolation { .. }
            | Error::WrongServerSig
            | Error::PacketAuth
            | Error::PacketSize(_)
            | Error::DecryptionError
            | Error::Inconsistent
            | Error::ChannelOpenFailure(_)
            | Error::RequestDenied
            | Error::Disconnect
            | Error::HUP
            | Error::ConnectionTimeout
            | Error::KeepaliveTimeout
            | Error::InactivityTimeout
            | Error::SendError
            | Error::RecvError => public(self).say(message),
            _ => self.to_string().say(message),
        }
    }
}

/// The machine for messages: the host, and the port if it is not 22.
fn label(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_owned()
    } else {
        format!("{host} port {port}")
    }
}

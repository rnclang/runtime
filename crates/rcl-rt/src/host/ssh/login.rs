//! One try to open a connection: reach the machine, check its key, log in,
//! and read the name of its kernel (sessions.md, sections 4.2, 6.1 and
//! 6.3). Each failure gets its code from the step where it happened.

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::{Algorithm, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{AlgorithmKind, ChannelMsg, client};
use tokio::net::TcpStream;
use tokio::time::Instant;
use zeroize::Zeroizing;

use super::known::{self, Key, Verdict};
use super::{Open, Settings, Verify, label};
use crate::diag::Code;
use crate::host::{Failure, Progress};

/// The most of the output of `uname -s` that a try keeps.
const KERNEL_MAX: usize = 256;

/// The settings of a session in the form that a try needs.
pub(super) struct Target {
    host: String,
    port: u16,
    user: String,
    key: Option<Arc<PrivateKey>>,
    password: Option<Zeroizing<String>>,
    agent: bool,
    agent_socket: Option<PathBuf>,
    check: Check,
    pub(super) connect_timeout: Duration,
    keep_alive: Duration,
}

/// How the key of the machine is checked.
#[derive(Clone)]
enum Check {
    /// It must be this key (the setting `hostKey`).
    Key(Key),
    /// It must be in the file of known hosts, or is added to it.
    File {
        path: PathBuf,
        add: bool,
        /// Held while the program adds a line to a file.
        lock: Arc<Mutex<()>>,
    },
}

impl Target {
    /// Reads the key, the password and `hostKey` of `settings`. A key that
    /// cannot be used fails with `RCL5303`, and a `hostKey` that is no key
    /// with `RCL5302`, before any try.
    pub(super) fn new(settings: &Settings, lock: &Arc<Mutex<()>>) -> Result<Target, Failure> {
        let machine = label(&settings.host, settings.port);
        let refuse = |why: String| {
            Failure::new(
                Code::AUTHENTICATION_FAILED,
                Progress::NotStarted,
                format!("cannot log in as {} on {machine}: {why}", settings.user),
            )
        };
        if settings.identity.is_none() && !settings.agent && settings.password.is_none() {
            return Err(refuse(
                "neither identity nor agent nor password is given".to_owned(),
            ));
        }
        let key = match &settings.identity {
            None => None,
            Some(text) => {
                let text = std::str::from_utf8(text)
                    .map_err(|_| refuse("the key of identity is not text".to_owned()))?;
                let passphrase = match &settings.passphrase {
                    None => None,
                    Some(p) => Some(Zeroizing::new(
                        String::from_utf8(p.to_vec())
                            .map_err(|_| refuse("the passphrase is not text".to_owned()))?,
                    )),
                };
                let key = russh::keys::decode_secret_key(text, passphrase.as_deref().map(|s| &**s))
                    .map_err(|e| refuse(unusable(&e, passphrase.is_some())))?;
                Some(Arc::new(key))
            }
        };
        let password = match &settings.password {
            None => None,
            Some(p) => Some(Zeroizing::new(
                String::from_utf8(p.to_vec())
                    .map_err(|_| refuse("the password is not text".to_owned()))?,
            )),
        };
        let check = match &settings.host_key {
            Some(text) => Check::Key(Key::parse(text).ok_or_else(|| {
                Failure::new(
                    Code::HOST_KEY_REJECTED,
                    Progress::NotStarted,
                    format!("hostKey of {machine} is not a key type followed by the key in base64"),
                )
            })?),
            None => Check::File {
                path: settings.known_hosts.clone(),
                add: settings.verify == Verify::New,
                lock: Arc::clone(lock),
            },
        };
        Ok(Target {
            host: settings.host.clone(),
            port: settings.port,
            user: settings.user.clone(),
            key,
            password,
            agent: settings.agent,
            agent_socket: settings.agent_socket.clone(),
            check,
            connect_timeout: settings.connect_timeout,
            keep_alive: settings.keep_alive,
        })
    }

    /// The machine for messages.
    pub(super) fn label(&self) -> String {
        label(&self.host, self.port)
    }

    /// The configuration of the client: keep-alive, and the types of host
    /// keys. If the file or `hostKey` has keys for the machine, `kinds` are
    /// their types, and the client asks for no other: a key of another type
    /// is rejected anyway, and a machine without the types of `kinds` then
    /// ends the exchange with the list of the types that it offers.
    fn config(&self, kinds: &[String]) -> client::Config {
        let mut preferred = russh::Preferred::default();
        if !kinds.is_empty() {
            preferred
                .key
                .to_mut()
                .retain(|a| kinds.contains(&key_kind(a)));
        }
        let mut config = client::Config::default();
        config.preferred = preferred;
        config.keepalive_interval = (!self.keep_alive.is_zero()).then_some(self.keep_alive);
        config.keepalive_max = 3;
        config.nodelay = true;
        config
    }
}

/// Why a key cannot be used, by the kind of the error.
fn unusable(error: &russh::keys::Error, passphrase: bool) -> String {
    match (error, passphrase) {
        (russh::keys::Error::KeyIsEncrypted, false) => {
            "the key of identity is encrypted, and no passphrase is given".to_owned()
        }
        (_, true) => "the key of identity cannot be read with the passphrase".to_owned(),
        (_, false) => "identity is not a private key in the OpenSSH or the PEM format".to_owned(),
    }
}

/// The type of key that a host key algorithm uses, as the file of known
/// hosts writes it: all RSA signatures use keys of the type `ssh-rsa`.
fn key_kind(algorithm: &Algorithm) -> String {
    match algorithm {
        Algorithm::Rsa { .. } => "ssh-rsa".to_owned(),
        other => other.as_str().to_owned(),
    }
}

/// The failure of a machine that offers no key of the types `kinds`, which
/// the file or `hostKey` has for it. `offered` are the algorithms that it
/// named. A machine that lost its known key is not a new machine, so
/// `verify: "new"` does not accept it either.
fn no_known_type(target: &Target, name: &str, kinds: &[String], offered: &[String]) -> Failure {
    let mut types: Vec<&str> = Vec::new();
    for algorithm in offered {
        let kind = match algorithm.as_str() {
            "rsa-sha2-256" | "rsa-sha2-512" => "ssh-rsa",
            other => other,
        };
        // A name in the protocol is printable ASCII (RFC 4251, section 6).
        // Anything else stays out of the message.
        if kind.bytes().all(|b| b.is_ascii_graphic()) && !types.contains(&kind) {
            types.push(kind);
        }
    }
    let kinds = kinds.join(", ");
    let known = match &target.check {
        Check::Key(_) => format!("hostKey is {kinds}"),
        Check::File { path, .. } => format!("{} has {kinds} for {name}", path.display()),
    };
    Failure::new(
        Code::HOST_KEY_REJECTED,
        Progress::NotStarted,
        format!(
            "the machine {} offers no key of a known type: {known}, the machine offers {}",
            target.label(),
            types.join(", ")
        ),
    )
}

/// The handler of `russh`: it checks the key of the machine and keeps the
/// reason when it refuses one.
pub(super) struct Client {
    machine: String,
    name: String,
    check: Check,
    refused: Arc<Mutex<Option<Failure>>>,
}

impl Client {
    fn refuse(&self, message: String) -> Result<bool, russh::Error> {
        *self.refused.lock().unwrap_or_else(PoisonError::into_inner) = Some(Failure::new(
            Code::HOST_KEY_REJECTED,
            Progress::NotStarted,
            message,
        ));
        Ok(false)
    }
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let machine = self.machine.clone();
        let PublicKeyOrCertificate::PublicKey { key: public, .. } = server_public_key else {
            return self.refuse(format!(
                "the machine {machine} shows a certificate, and certificates of machines are not used"
            ));
        };
        let Some(key) = public.to_bytes().ok().and_then(Key::from_blob) else {
            return self.refuse(format!(
                "the key of the machine {machine} cannot be encoded"
            ));
        };
        let (path, add, lock) = match &self.check {
            Check::Key(want) => {
                if *want == key {
                    return Ok(true);
                }
                return self.refuse(format!(
                    "the key of the machine {machine} is not hostKey: hostKey is {} {}, the machine shows {} {}",
                    want.kind,
                    want.fingerprint(),
                    key.kind,
                    key.fingerprint()
                ));
            }
            Check::File { path, add, lock } => (path.clone(), *add, Arc::clone(lock)),
        };
        let name = self.name.clone();
        let file = path.clone();
        let shown = key.clone();
        let found = tokio::task::spawn_blocking(move || -> io::Result<(Verdict, bool)> {
            let verdict = known::check(&known::read(&file)?, &name, &shown);
            if verdict != Verdict::Unknown || !add {
                return Ok((verdict, false));
            }
            let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
            let before = known::add(&file, &name, &shown)?;
            Ok((before.clone(), before == Verdict::Unknown))
        })
        .await;
        let path = path.display();
        let (verdict, added) = match found {
            Ok(Ok(found)) => found,
            Ok(Err(e)) => {
                return self.refuse(format!(
                    "the key of the machine {machine} cannot be checked: the file of known hosts {path} cannot be used: {e}"
                ));
            }
            Err(e) => {
                return self.refuse(format!(
                    "the key of the machine {machine} cannot be checked: {e}"
                ));
            }
        };
        match verdict {
            Verdict::Known => Ok(true),
            Verdict::Unknown if added => Ok(true),
            Verdict::Unknown => self.refuse(format!(
                "the machine {machine} is not known: {path} has no key for {}; the machine shows {} {}",
                self.name,
                key.kind,
                key.fingerprint()
            )),
            Verdict::Differs(line, expected) => self.refuse(format!(
                "the key of the machine {machine} differs from {path}:{line}: the file has {} {}, the machine shows {} {}",
                expected.kind,
                expected.fingerprint(),
                key.kind,
                key.fingerprint()
            )),
            Verdict::Revoked(line) => self.refuse(format!(
                "the key {} {} of the machine {machine} is revoked in {path}:{line}",
                key.kind,
                key.fingerprint()
            )),
        }
    }
}

/// A failure of the kind "the machine cannot be reached".
fn unreachable(message: String) -> Failure {
    Failure::new(Code::HOST_UNREACHABLE, Progress::NotStarted, message)
}

/// One try: reach the machine directly or through `via`, check its key, log
/// in, and read the name of its kernel. The caller limits its time.
pub(super) async fn attempt(
    target: Arc<Target>,
    via: Option<Arc<Open>>,
) -> Result<(client::Handle<Client>, String), Failure> {
    let machine = target.label();
    let name = known::name(&target.host, target.port);
    let kinds = match &target.check {
        Check::Key(key) => vec![key.kind.clone()],
        Check::File { path, .. } => {
            let path = path.clone();
            let name = name.clone();
            tokio::task::spawn_blocking(move || {
                known::read(&path)
                    .map(|text| known::kinds(&text, &name))
                    .unwrap_or_default()
            })
            .await
            .unwrap_or_default()
        }
    };
    let refused = Arc::new(Mutex::new(None));
    let client = Client {
        machine: machine.clone(),
        name: name.clone(),
        check: target.check.clone(),
        refused: Arc::clone(&refused),
    };
    let config = Arc::new(target.config(&kinds));
    let connected = match &via {
        Some(via) => {
            let channel = via
                .handle()
                .channel_open_direct_tcpip(
                    target.host.clone(),
                    u32::from(target.port),
                    "127.0.0.1",
                    0,
                )
                .await
                .map_err(|e| through(&via.label, &machine, &e))?;
            client::connect_stream(config, channel.into_stream(), client).await
        }
        None => {
            let stream = reach(&target).await?;
            client::connect_stream(config, stream, client).await
        }
    };
    let mut handle = connected.map_err(|e| {
        refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_else(|| match &e {
                russh::Error::NoCommonAlgo {
                    kind: AlgorithmKind::Key,
                    theirs,
                    ..
                } if !kinds.is_empty() => no_known_type(&target, &name, &kinds, theirs),
                _ => unreachable(format!(
                    "the connection to the machine {machine} ended before the login: {e}"
                )),
            })
    })?;
    log_in(&mut handle, &target, &machine).await?;
    let kernel = kernel(&handle, &machine).await?;
    Ok((handle, kernel))
}

/// The failure of a connection through the machine of another session.
fn through(via: &str, machine: &str, error: &russh::Error) -> Failure {
    let why = match error {
        russh::Error::ChannelOpenFailure(russh::ChannelOpenFailure::ConnectFailed) => {
            format!("{via} cannot connect to it")
        }
        russh::Error::ChannelOpenFailure(russh::ChannelOpenFailure::AdministrativelyProhibited) => {
            format!("{via} does not allow forwarded connections")
        }
        russh::Error::ChannelOpenFailure(other) => format!("{via} refused: {other:?}"),
        _ => format!("the connection to {via} was lost"),
    };
    unreachable(format!(
        "the machine {machine} cannot be reached through {via}: {why}"
    ))
}

/// Resolves the name of the machine and connects to its addresses in turn.
/// Each address gets an equal part of the time that is left.
async fn reach(target: &Target) -> Result<TcpStream, Failure> {
    let machine = target.label();
    let addresses: Vec<SocketAddr> =
        match tokio::net::lookup_host((target.host.as_str(), target.port)).await {
            Ok(found) => found.collect(),
            Err(_) => Vec::new(),
        };
    if addresses.is_empty() {
        return Err(unreachable(format!(
            "the name {} does not resolve",
            target.host
        )));
    }
    let until = Instant::now() + target.connect_timeout;
    let mut refused = 0;
    let mut other = None;
    for (i, address) in addresses.iter().enumerate() {
        let left = until.saturating_duration_since(Instant::now());
        let share = left / u32::try_from(addresses.len() - i).unwrap_or(u32::MAX);
        match tokio::time::timeout(share, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Ok(Err(e)) if e.kind() == io::ErrorKind::ConnectionRefused => refused += 1,
            Ok(Err(e)) => other = Some(e),
            Err(_) => {}
        }
    }
    if refused == addresses.len() {
        return Err(unreachable(format!(
            "the machine {machine} refuses the connection"
        )));
    }
    Err(unreachable(match other {
        Some(e) => format!("the machine {machine} does not answer: {e}"),
        None => format!("the machine {machine} does not answer"),
    }))
}

/// Logs in with the key, then the agent, then the password, as far as they
/// are given. A method that the machine refuses leads to the next one.
async fn log_in(
    handle: &mut client::Handle<Client>,
    target: &Target,
    machine: &str,
) -> Result<(), Failure> {
    let user = target.user.as_str();
    let mut refused: Vec<String> = Vec::new();
    let lost = |refused: &[String]| {
        if refused.is_empty() {
            unreachable(format!(
                "the connection to the machine {machine} ended during the login"
            ))
        } else {
            Failure::new(
                Code::AUTHENTICATION_FAILED,
                Progress::NotStarted,
                format!(
                    "the machine {machine} closed the connection after it refused {} for the user {user}",
                    refused.join(", ")
                ),
            )
        }
    };
    if let Some(key) = &target.key {
        let hash = if key.algorithm().is_rsa() {
            handle
                .best_supported_rsa_hash()
                .await
                .map_err(|_| lost(&refused))?
                .flatten()
        } else {
            None
        };
        let result = handle
            .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::clone(key), hash))
            .await
            .map_err(|_| lost(&refused))?;
        if result.success() {
            return Ok(());
        }
        refused.push("the key of identity".to_owned());
    }
    if target.agent {
        match &target.agent_socket {
            None => refused.push("the agent, because SSH_AUTH_SOCK is not set".to_owned()),
            Some(socket) => match agent(handle, user, socket).await {
                Ok(true) => return Ok(()),
                Ok(false) => refused.push("the keys of the agent".to_owned()),
                Err(Agent::Lost) => return Err(lost(&refused)),
                Err(Agent::Unusable(why)) => refused.push(format!("the agent, because {why}")),
            },
        }
    }
    if let Some(password) = &target.password {
        let result = handle
            .authenticate_password(user, password.as_str())
            .await
            .map_err(|_| lost(&refused))?;
        if result.success() {
            return Ok(());
        }
        refused.push("the password".to_owned());
    }
    Err(Failure::new(
        Code::AUTHENTICATION_FAILED,
        Progress::NotStarted,
        format!(
            "the machine {machine} refuses the login of the user {user}: it did not accept {}",
            refused.join(", ")
        ),
    ))
}

/// Why the agent gave no login.
enum Agent {
    /// The connection ended.
    Lost,
    /// The agent cannot be reached or did not answer.
    Unusable(String),
}

/// Tries each key of the agent at `socket`. Gives whether one was accepted.
async fn agent(
    handle: &mut client::Handle<Client>,
    user: &str,
    socket: &std::path::Path,
) -> Result<bool, Agent> {
    let mut agent = AgentClient::connect_uds(socket)
        .await
        .map_err(|e| Agent::Unusable(format!("{} cannot be reached: {e}", socket.display())))?;
    let identities = agent
        .request_identities()
        .await
        .map_err(|e| Agent::Unusable(format!("it does not list its keys: {e}")))?;
    let mut rsa_hash = None;
    for identity in identities {
        let AgentIdentity::PublicKey { key, .. } = identity else {
            continue;
        };
        let hash = if key.algorithm().is_rsa() {
            if rsa_hash.is_none() {
                rsa_hash = Some(
                    handle
                        .best_supported_rsa_hash()
                        .await
                        .map_err(|_| Agent::Lost)?
                        .flatten(),
                );
            }
            rsa_hash.flatten()
        } else {
            None
        };
        match handle
            .authenticate_publickey_with(user, key, hash, &mut agent)
            .await
        {
            Ok(result) if result.success() => return Ok(true),
            Ok(_) => {}
            Err(russh::AgentAuthError::Send(_)) => return Err(Agent::Lost),
            Err(russh::AgentAuthError::Key(e)) => {
                return Err(Agent::Unusable(format!("it did not sign: {e}")));
            }
        }
    }
    Ok(false)
}

/// Reads the name of the kernel of the machine with `uname -s` through a
/// channel of the new connection (sessions.md, section 4.2). A machine that
/// gives no name fails with `RCL5307`; a connection that ends first is
/// `RCL5301`.
async fn kernel(handle: &client::Handle<Client>, machine: &str) -> Result<String, Failure> {
    let lost = || {
        unreachable(format!(
            "the connection to the machine {machine} ended before it named its system"
        ))
    };
    let no_name = |why: &str| {
        Failure::new(
            Code::SYSTEM_MISMATCH,
            Progress::NotStarted,
            format!("the machine {machine} did not name its system: {why}"),
        )
    };
    let mut channel = handle.channel_open_session().await.map_err(|_| lost())?;
    channel.exec(true, "uname -s").await.map_err(|_| lost())?;
    let mut out = Vec::new();
    let mut status = None;
    let mut refused = false;
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Data { data }) => {
                let room = KERNEL_MAX.saturating_sub(out.len());
                out.extend_from_slice(&data[..data.len().min(room)]);
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => status = Some(exit_status),
            Some(ChannelMsg::Failure) => refused = true,
            Some(ChannelMsg::Close) => break,
            None => {
                if status.is_some() || refused {
                    break;
                }
                return Err(lost());
            }
            Some(_) => {}
        }
    }
    let text = String::from_utf8_lossy(&out);
    let name = text.lines().next().unwrap_or_default().trim();
    match status {
        _ if refused => Err(no_name("it refused to run uname -s")),
        Some(0) if !name.is_empty() => Ok(name.to_owned()),
        Some(0) => Err(no_name("uname -s printed nothing")),
        Some(code) => Err(no_name(&format!(
            "uname -s ended with the exit code {code}"
        ))),
        None => Err(no_name("uname -s ended without an exit code")),
    }
}

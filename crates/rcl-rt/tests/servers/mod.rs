//! What the tests of network operations share: servers and a proxy on
//! 127.0.0.1 that a test starts itself, certificates that it makes, and a
//! machine whose proxy variables and certificate store the test sets.
//!
//! With `RCL_TEST_SSH_GATEWAY`, the machine opens its connections through the
//! server of `tests/ssh/start.sh`. The variable is the address by which that
//! server reaches the machine of the tests, whose servers then listen on
//! every address.

// Each test file uses a part of this module.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, date_time_ymd};
use rcl_rt::clock::{SystemClock, Watch};
use rcl_rt::host::local::Local;
use rcl_rt::host::posix::Posix;
use rcl_rt::host::ssh::{Driver, Settings, Verify};
use rcl_rt::host::{
    Connection, ExecRequest, ExecResult, Failure, FileInfo, Machine, NetSettings, Network, Route,
    Source, Stream, WriteRequest, Written,
};
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::{ServerConfig, ServerConnection, StreamOwned};

/// A name that the machine and the proxy of the test find on 127.0.0.1. A
/// proxy is never used for `localhost` and the loopback addresses
/// (network.md, section 3.2), so a test of a proxy needs another name.
pub const NAMED: &str = "server.test";

/// The host to connect to for `host`.
fn found(host: &str) -> &str {
    if host == NAMED { "127.0.0.1" } else { host }
}

/// The machine of the test with settings of its own.
#[derive(Default)]
pub struct TestMachine {
    pub settings: NetSettings,
}

impl TestMachine {
    /// A machine with these proxy variables.
    pub fn with(variables: &[(&str, &str)]) -> TestMachine {
        TestMachine {
            settings: NetSettings {
                variables: variables
                    .iter()
                    .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
                    .collect(),
                store: Vec::new(),
            },
        }
    }

    /// The machine with a certificate store.
    pub fn trusting(mut self, pem: &str) -> TestMachine {
        self.settings.store = pem.as_bytes().to_vec();
        self
    }
}

impl Machine for TestMachine {
    fn name(&self) -> &str {
        "local"
    }

    fn exec(
        &self,
        request: &ExecRequest,
        _: &Watch<'_>,
        _: &mut dyn FnMut(Stream, &[u8]),
    ) -> Result<ExecResult, Failure> {
        panic!("a network operation started the process {:?}", request.cmd);
    }

    fn stat(&self, path: &str) -> Result<Option<FileInfo>, Failure> {
        Local.stat(path)
    }

    fn read(&self, path: &str) -> Result<Box<dyn Read + Send>, Failure> {
        Local.read(path)
    }

    fn open(&self, path: &str) -> Result<(u64, Box<dyn Read + Send>), Failure> {
        Local.open(path)
    }

    fn write(&self, request: &WriteRequest, watch: &Watch<'_>) -> Result<Written, Failure> {
        Local.write(request, watch)
    }

    fn write_from(
        &self,
        request: &WriteRequest,
        content: Source<'_>,
        watch: &Watch<'_>,
    ) -> Result<Written, Failure> {
        Local.write_from(request, content, watch)
    }

    fn network(&self) -> Result<Route<'_>, Failure> {
        Ok(Route::Session(self))
    }
}

impl Network for TestMachine {
    fn connect(
        &self,
        host: &str,
        port: u16,
        limit: Duration,
        watch: &Watch<'_>,
    ) -> Result<Box<dyn Connection>, Failure> {
        let host = found(host);
        match remote() {
            Some((machine, gateway)) => {
                let here = ["127.0.0.1", "localhost"].contains(&host);
                let host = if here { gateway } else { host };
                machine.connect(host, port, limit, watch)
            }
            None => Local.connect(host, port, limit, watch),
        }
    }

    fn settings(&self, _: &Watch<'_>) -> Result<NetSettings, Failure> {
        Ok(self.settings.clone())
    }
}

/// The machine of the ssh server of the tests and the address by which it
/// reaches this one, if the tests run through it. All tests of a program
/// share one connection.
fn remote() -> Option<&'static (Posix, String)> {
    static REMOTE: OnceLock<Option<(Posix, String)>> = OnceLock::new();
    REMOTE
        .get_or_init(|| {
            let gateway = std::env::var("RCL_TEST_SSH_GATEWAY").ok()?;
            let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name}"));
            let known = std::env::temp_dir().join(format!("rcl-net-{}", std::process::id()));
            let host = std::env::var("RCL_TEST_SSH_HOST");
            let host = host.as_deref().unwrap_or("127.0.0.1");
            let mut settings = Settings::new(host, "rcl", known.clone());
            settings.port = var("RCL_TEST_SSH_PORT").parse().unwrap();
            let key = std::path::Path::new(&var("RCL_TEST_SSH_KEYS")).join("id_ed25519");
            settings.identity = Some(std::fs::read(key).unwrap().into());
            settings.verify = Verify::New;
            let clock = SystemClock::new();
            let watch = Watch {
                clock: &clock,
                deadline: None,
            };
            let connection = Driver::new().open_once(&settings, None, &watch).unwrap();
            let _ = std::fs::remove_file(known);
            Some((Posix::new("ssh", Arc::new(connection)), gateway))
        })
        .as_ref()
}

/// Whether the machine of the test opens its connections through ssh.
pub fn through_ssh() -> bool {
    std::env::var_os("RCL_TEST_SSH_GATEWAY").is_some()
}

/// The address on which the servers of the tests listen.
fn listening() -> &'static str {
    if through_ssh() {
        "0.0.0.0:0"
    } else {
        "127.0.0.1:0"
    }
}

/// A certificate authority of the test.
pub struct Authority {
    issuer: Issuer<'static, KeyPair>,
    /// Its certificate.
    pub pem: String,
}

impl Authority {
    pub fn new() -> Authority {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let pem = params.self_signed(&key).unwrap().pem();
        Authority {
            issuer: Issuer::new(params, key),
            pem,
        }
    }

    /// The configuration of a server with a certificate for `name` that
    /// ends with the year `until`.
    pub fn server(&self, name: &str, until: i32) -> Arc<ServerConfig> {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
        params.not_after = date_time_ymd(until, 12, 31);
        let certificate = params.signed_by(&key, &self.issuer).unwrap();
        #[allow(deprecated)] // As in the client: ring is the one provider.
        let provider = rustls::crypto::ring::default_provider();
        let config = ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![certificate.der().clone()],
                PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap();
        Arc::new(config)
    }
}

/// A request as a server got it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Got {
    /// The first line.
    pub line: String,
    /// The other lines of the head, as they came.
    pub headers: Vec<String>,
    /// The body without its framing.
    pub body: Vec<u8>,
}

impl Got {
    /// The value of the header `name`.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find_map(|line| {
            let (n, value) = line.split_once(": ")?;
            n.eq_ignore_ascii_case(name).then_some(value)
        })
    }
}

/// Reads a request, or gives `None` if the client closed the connection.
fn read_request(from: &mut impl BufRead) -> Option<Got> {
    let mut line = || {
        let mut text = String::new();
        from.read_line(&mut text).ok()?;
        text.strip_suffix("\r\n").map(str::to_owned)
    };
    let mut got = Got {
        line: line()?,
        ..Got::default()
    };
    loop {
        let text = line()?;
        if text.is_empty() {
            break;
        }
        got.headers.push(text);
    }
    if got.header("transfer-encoding") == Some("chunked") {
        loop {
            let mut size = String::new();
            from.read_line(&mut size).ok()?;
            let size = usize::from_str_radix(size.trim(), 16).ok()?;
            let mut chunk = vec![0; size + 2];
            from.read_exact(&mut chunk).ok()?;
            assert_eq!(&chunk[size..], b"\r\n");
            if size == 0 {
                break;
            }
            got.body.extend_from_slice(&chunk[..size]);
        }
    } else if let Some(length) = got.header("content-length") {
        got.body = vec![0; length.parse().ok()?];
        from.read_exact(&mut got.body).ok()?;
    }
    Some(got)
}

/// Gives the bytes of the answer to a request.
type Reply = dyn Fn(&Got) -> Vec<u8> + Send + Sync;

/// A server on 127.0.0.1.
pub struct Server {
    pub port: u16,
    got: Arc<Mutex<Vec<Got>>>,
}

impl Server {
    /// A server that answers each request with what `reply` gives, and then
    /// closes the connection. With `tls` it speaks `https`.
    pub fn new(
        tls: Option<Arc<ServerConfig>>,
        reply: impl Fn(&Got) -> Vec<u8> + Send + Sync + 'static,
    ) -> Server {
        let got = Arc::new(Mutex::new(Vec::new()));
        let reply: Arc<Reply> = Arc::new(reply);
        let seen = Arc::clone(&got);
        let port = listen(move |stream| match &tls {
            None => {
                let mut from = BufReader::new(stream);
                serve(&mut from, &seen, &*reply);
                finish(&from.into_inner());
            }
            Some(config) => {
                let tls = ServerConnection::new(Arc::clone(config)).unwrap();
                let mut from = BufReader::new(StreamOwned::new(tls, stream));
                serve(&mut from, &seen, &*reply);
                let mut stream = from.into_inner();
                stream.conn.send_close_notify();
                let _ = stream.flush();
                finish(&stream.sock);
            }
        });
        Server { port, got }
    }

    /// The requests that the server got.
    pub fn got(&self) -> Vec<Got> {
        self.got.lock().unwrap().clone()
    }
}

fn serve<S: Read + Write>(from: &mut BufReader<S>, seen: &Mutex<Vec<Got>>, reply: &Reply) {
    if let Some(request) = read_request(from) {
        let answer = reply(&request);
        seen.lock().unwrap().push(request);
        let _ = from.get_mut().write_all(&answer);
        let _ = from.get_mut().flush();
    }
}

/// Closes a connection so that the client reads everything that was sent.
fn finish(stream: &TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let _ = std::io::copy(&mut { stream }, &mut std::io::sink());
}

/// Listens on a port of 127.0.0.1 and gives each connection to `serve` on
/// a thread of its own.
pub fn listen(serve: impl Fn(TcpStream) + Send + Sync + 'static) -> u16 {
    let listener = TcpListener::bind(listening()).unwrap();
    let port = listener.local_addr().unwrap().port();
    let serve = Arc::new(serve);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let serve = Arc::clone(&serve);
            thread::spawn(move || serve(stream.unwrap()));
        }
    });
    port
}

/// An HTTP proxy on 127.0.0.1.
pub struct Proxy {
    pub port: u16,
    got: Arc<Mutex<Vec<Got>>>,
}

impl Proxy {
    /// A proxy that asks for `login`, the value of `Proxy-Authorization`,
    /// if there is one.
    pub fn new(login: Option<&'static str>) -> Proxy {
        let got = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&got);
        let port = listen(move |stream| {
            let mut from = BufReader::new(stream);
            let Some(request) = read_request(&mut from) else {
                return;
            };
            let allowed = login.is_none() || request.header("proxy-authorization") == login;
            let mut words = request.line.split(' ');
            let method = words.next().unwrap().to_owned();
            let target = words.next().unwrap().to_owned();
            // The client can be done as soon as it has the answer, and the
            // test then reads the requests.
            seen.lock().unwrap().push(request);
            let mut client = from.into_inner();
            if !allowed {
                let _ = client.write_all(
                    b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n",
                );
            } else if method == "CONNECT" {
                let (host, port) = target.rsplit_once(':').unwrap();
                let server = TcpStream::connect(format!("{}:{port}", found(host))).unwrap();
                client
                    .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .unwrap();
                let (mut up, mut down) = (client.try_clone().unwrap(), server.try_clone().unwrap());
                let copy = thread::spawn(move || {
                    let _ = std::io::copy(&mut up, &mut down);
                    let _ = down.shutdown(Shutdown::Write);
                });
                let _ = std::io::copy(&mut { &server }, &mut client);
                let _ = client.shutdown(Shutdown::Write);
                let _ = copy.join();
            } else {
                // The body of the answer shows that the proxy gave it.
                let _ = client.write_all(&answer(200, &[], b"by the proxy"));
            }
            finish(&client);
        });
        Proxy { port, got }
    }

    /// The requests that the proxy got.
    pub fn got(&self) -> Vec<Got> {
        self.got.lock().unwrap().clone()
    }
}

/// An answer with a length.
pub fn answer(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status} Text\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    let mut out = out.into_bytes();
    out.extend_from_slice(body);
    out
}

/// A port of 127.0.0.1 on which nothing listens.
pub fn closed_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

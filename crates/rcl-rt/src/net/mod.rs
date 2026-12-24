//! The client of the network operations (design/runtime.md, section 6;
//! network.md, section 3): HTTP/1.1 over a connection that a machine opens,
//! with TLS in the program.
//!
//! [`Client::send`] sends one request on a connection of its own and gives
//! the head of the answer and a reader for its body. The operations decide
//! about statuses, redirections and sizes.
//!
//! Nothing of a request reaches a process, a file or an environment. The
//! messages of failures name the server only if the operation says that its
//! URL is public, and never hold more of the URL than the host and the
//! port.

mod message;
mod proxy;
pub(crate) mod trust;
pub mod url;

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};

use crate::clock::Watch;
use crate::diag::Code;
use crate::host::local::Local;
use crate::host::{Connection, Failure, Machine, NetSettings, Network, Progress, Route};
use crate::message::{Message, Quote, Shown, public};
use crate::say;

pub use message::{Answer, Body, basic};
pub use url::Url;

/// What a request sends. The headers of the caller come after those of the
/// client, and one with the same name replaces the one of the client.
pub struct Request<'a, 'b> {
    /// The method, such as `GET`.
    pub method: &'a str,
    /// Where the request goes.
    pub url: &'a Url,
    /// The headers, with names and values that HTTP allows.
    pub headers: &'a [(String, String)],
    /// The body.
    pub body: Content<'b>,
}

/// The body of a request.
pub enum Content<'a> {
    /// No body, and no header about it.
    None,
    /// These bytes, with their length.
    Bytes(&'a [u8]),
    /// The bytes of a reader to its end, in chunks. An error of the reader
    /// that was made from a [`Failure`] is the failure of the request. After
    /// `WouldBlock` the request looks at its limits and reads again.
    Stream(&'a mut dyn Read),
    /// This many bytes of a reader, with their length. A reader that ends
    /// earlier fails the request.
    Sized(u64, &'a mut dyn Read),
}

/// A client for the requests of one try of an operation.
pub struct Client<'a> {
    network: &'a dyn Network,
    watch: Watch<'a>,
    settings: NetSettings,
    ca: Option<&'a str>,
    limit: Duration,
    /// Whether messages may name a server.
    public: bool,
    /// Made for the first `https` URL.
    tls: Option<Arc<ClientConfig>>,
}

impl<'a> Client<'a> {
    /// A client whose connections start from `machine`. `ca` replaces the
    /// roots that are trusted, `limit` is the time in which a connection to
    /// a server must stand, and `public` says whether the URLs are public.
    pub fn new(
        machine: &'a dyn Machine,
        watch: Watch<'a>,
        ca: Option<&'a str>,
        limit: Duration,
        public: bool,
    ) -> Result<Client<'a>, Failure> {
        let network = match machine.network()? {
            Route::Program => &Local,
            Route::Session(network) => network,
            #[cfg(feature = "world")]
            Route::Answered(_) => {
                return Err(Failure::new(
                    Code::OPERATION_FAILED,
                    Progress::NotStarted,
                    "a scripted machine has no network",
                ));
            }
        };
        let settings = network.settings(&watch)?;
        Ok(Client {
            network,
            watch,
            settings,
            ca,
            limit,
            public,
            tls: None,
        })
    }

    /// Says whether the messages of the next requests may name a server.
    pub fn set_public(&mut self, public: bool) {
        self.public = public;
    }

    /// Sends a request and reads the head of its answer.
    ///
    /// Until the first byte of the request is sent, a failure has the
    /// progress `NotStarted`: `RCL5501` for a server that was not reached
    /// and `RCL5502` for one that is not trusted. After that it has the
    /// progress `Unknown`, with `RCL5505` for a connection that ended
    /// early. A deadline or a cancellation has the progress `Unknown` at
    /// any time (execution.md, section 3.5).
    pub fn send(&mut self, request: Request<'_, '_>) -> Result<Answer<'a>, Failure> {
        let url = request.url;
        let proxy = proxy::choose(&self.settings, url).map_err(unreachable)?;
        let limit = i64::try_from(self.limit.as_nanos()).unwrap_or(i64::MAX);
        let until = self.watch.clock.elapsed().saturating_add(limit);
        let mut wire = self.connect(proxy.as_ref(), url, until)?;
        let connection: Box<dyn Connection + 'a> = if url.secure {
            if let Some(proxy) = &proxy {
                wire = self.tunnel(wire, proxy, url)?;
            }
            Box::new(self.secure(wire, url)?)
        } else {
            wire.until = None;
            Box::new(wire)
        };
        let through = proxy.filter(|_| !url.secure);
        let answer = message::exchange(connection, request, through.as_ref(), &self.watch)?;
        if through.is_some() && answer.status == 407 {
            return Err(unreachable(
                "the proxy cannot be used: it asks for a user name and a password that it accepts",
            ));
        }
        Ok(answer)
    }

    /// The server for messages.
    fn server(&self, url: &Url) -> Shown {
        Quote::new(format_args!("the server {}", url.place()), self.public).or("the server")
    }

    /// Opens a connection to the proxy, or to the server without one.
    fn connect(&self, proxy: Option<&Url>, url: &Url, until: i64) -> Result<Wire<'a>, Failure> {
        let to = proxy.unwrap_or(url);
        let connection = self
            .network
            .connect(&to.host, to.port, self.limit, &self.watch)
            .map_err(|failure| {
                if let Some(stop) = stopped(&self.watch) {
                    return stop;
                }
                let peer = match proxy {
                    Some(proxy) => say!("the proxy {}", public(proxy.place())),
                    None => self.server(url).into(),
                };
                Failure {
                    message: say!("{} was not reached: {}", peer, failure.message),
                    ..failure
                }
            })?;
        Ok(Wire {
            connection,
            watch: self.watch,
            until: Some(until),
        })
    }

    /// Asks the proxy for a tunnel to the server.
    fn tunnel(&self, wire: Wire<'a>, proxy: &Url, url: &Url) -> Result<Wire<'a>, Failure> {
        let refused = |why: Message| {
            unreachable(say!(
                "the proxy {} did not open a tunnel to {}: {}",
                public(proxy.place()),
                self.server(url),
                why
            ))
        };
        let (wire, status) = message::tunnel(wire, proxy, url)
            .map_err(|e| Failure::from_io(e).unwrap_or_else(|e| refused(say!("{}", e))))?;
        if !(200..300).contains(&status) {
            return Err(refused(say!("it answered with the status {}", status)));
        }
        Ok(wire)
    }

    /// Makes the TLS connection and verifies the server.
    fn secure(
        &mut self,
        mut wire: Wire<'a>,
        url: &Url,
    ) -> Result<StreamOwned<ClientConnection, Wire<'a>>, Failure> {
        let failed = |why: Message, client: &Self| {
            unreachable(say!("no TLS connection to {}: {}", client.server(url), why))
        };
        let config = match &self.tls {
            Some(config) => Arc::clone(config),
            None => {
                let now = self.watch.clock.now();
                let config = trust::config(self.ca, &self.settings.store, now)
                    .map_err(|e| failed(e.to_string().into(), self))?;
                Arc::clone(self.tls.insert(Arc::new(config)))
            }
        };
        let name = ServerName::try_from(url.host.clone())
            .map_err(|_| failed("its name is not a DNS name or an address".into(), self))?;
        let mut tls =
            ClientConnection::new(config, name).map_err(|e| failed(e.to_string().into(), self))?;
        while tls.is_handshaking() {
            tls.complete_io(&mut wire)
                .map_err(|e| match Failure::from_io(e) {
                    Ok(failure) => failure,
                    Err(e) => match e.get_ref().and_then(|e| e.downcast_ref()) {
                        Some(rustls::Error::InvalidCertificate(why)) => Failure::new(
                            Code::SERVER_NOT_TRUSTED,
                            Progress::NotStarted,
                            say!(
                                "the certificate of {} is not trusted: {}",
                                self.server(url),
                                trust::why(why)
                            ),
                        ),
                        _ => failed(say!("{}", e), self),
                    },
                })?;
        }
        wire.until = None;
        Ok(StreamOwned::new(tls, wire))
    }
}

/// A server or a proxy that was not reached.
fn unreachable(message: impl Into<Message>) -> Failure {
    Failure::new(Code::SERVER_UNREACHABLE, Progress::NotStarted, message)
}

/// The failure of a request that must end now: its deadline passed, or the
/// run was canceled.
fn stopped(watch: &Watch<'_>) -> Option<Failure> {
    let code = watch.stop()?;
    let why = if code == Code::CANCELED {
        "the run was canceled during the request"
    } else {
        "the request did not end before its deadline"
    };
    Some(Failure::new(code, Progress::Unknown, why))
}

/// A connection that ends when the run is canceled or a limit passes. The
/// error for a cancellation and for the deadline is made from a
/// [`Failure`].
struct Wire<'a> {
    connection: Box<dyn Connection>,
    watch: Watch<'a>,
    /// The moment of the clock at which the connection to the server must
    /// stand, or `None` when it does.
    until: Option<i64>,
}

impl Wire<'_> {
    /// Calls `f` until it gives something else than `WouldBlock`.
    fn poll(
        &mut self,
        mut f: impl FnMut(&mut dyn Connection) -> io::Result<usize>,
    ) -> io::Result<usize> {
        loop {
            if let Some(stop) = stopped(&self.watch) {
                return Err(stop.into());
            }
            if self
                .until
                .is_some_and(|until| self.watch.clock.elapsed() >= until)
            {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    Message::from("no answer within connectTimeout"),
                ));
            }
            match f(&mut *self.connection) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                result => return result,
            }
        }
    }
}

impl Read for Wire<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.poll(|c| c.read(buf))
    }
}

impl Write for Wire<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.poll(|c| c.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.poll(|c| c.flush().map(|()| 0)).map(drop)
    }
}

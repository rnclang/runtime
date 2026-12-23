//! Connections of the machine of the program (design/runtime.md, section
//! 4.2), and what it says about its network.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use crate::clock::Watch;
use crate::diag::Code;
use crate::host::{
    CERTIFICATE_STORES, Connection, Failure, NetSettings, PROXY_VARIABLES, Progress, STORE_MAX,
};
use crate::message::{Message, public};
use crate::say;

/// How long a read or a write of a connection waits before its caller
/// looks at the deadline and the cancellation.
const POLL: Duration = Duration::from_millis(20);
/// The least time that one address of a name gets, within the limit.
const LEAST: Duration = Duration::from_secs(1);

/// Opens a connection. A thread resolves the name and tries the addresses,
/// because neither can be stopped: when the run is canceled or a limit
/// passes, the call ends at once, and the thread ends by itself.
pub(super) fn connect(
    host: &str,
    port: u16,
    limit: Duration,
    watch: &Watch<'_>,
) -> Result<Box<dyn Connection>, Failure> {
    let unreachable =
        |why: Message| Failure::new(Code::SERVER_UNREACHABLE, Progress::NotStarted, why);
    let late = || {
        unreachable(say!(
            "no connection within {}",
            public(format!("{limit:?}"))
        ))
    };
    let start = Instant::now();
    let (to, result) = mpsc::channel();
    let name = host.to_owned();
    thread::spawn(move || {
        let _ = to.send(open(&name, port, start, limit));
    });
    loop {
        if let Some(code) = watch.stop() {
            return Err(Failure::new(
                code,
                Progress::NotStarted,
                "the call ended while the connection was opened",
            ));
        }
        let left = limit.saturating_sub(start.elapsed());
        match result.recv_timeout(left.min(POLL)) {
            Ok(Ok(stream)) => return Ok(Box::new(stream)),
            Ok(Err(e)) if e.kind() == io::ErrorKind::TimedOut => return Err(late()),
            Ok(Err(e)) => return Err(unreachable(say!("{}", e))),
            Err(RecvTimeoutError::Timeout) if left.is_zero() => return Err(late()),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(unreachable("the thread that connects ended".into()));
            }
        }
    }
}

/// Resolves the name and connects to it.
fn open(host: &str, port: u16, start: Instant, limit: Duration) -> io::Result<TcpStream> {
    // The texts of the resolver are a fixed list. They do not quote the name.
    let addresses = (host, port)
        .to_socket_addrs()
        .map_err(|e| io::Error::new(e.kind(), say!("{}", public(&e))))?;
    first(by_turns(addresses), start, limit)
}

/// Tries the addresses one after the other. Each one gets an equal part of
/// the limit, so that an address without a route does not use up the whole
/// time.
fn first(addresses: Vec<SocketAddr>, start: Instant, limit: Duration) -> io::Result<TcpStream> {
    let count = u32::try_from(addresses.len()).unwrap_or(u32::MAX).max(1);
    let each = (limit / count).max(LEAST);
    let mut last = io::Error::new(
        io::ErrorKind::NotFound,
        Message::from("the name has no address"),
    );
    for address in addresses {
        let left = limit.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        match TcpStream::connect_timeout(&address, each.min(left)) {
            Ok(stream) => {
                stream.set_nodelay(true)?;
                stream.set_read_timeout(Some(POLL))?;
                stream.set_write_timeout(Some(POLL))?;
                return Ok(stream);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The addresses with the two families by turns, starting with the family
/// that the resolver put first.
fn by_turns(addresses: impl Iterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut rest: VecDeque<SocketAddr> = addresses.collect();
    let mut out: Vec<SocketAddr> = Vec::with_capacity(rest.len());
    while !rest.is_empty() {
        let next = out
            .last()
            .and_then(|last| rest.iter().position(|a| a.is_ipv4() != last.is_ipv4()))
            .unwrap_or(0);
        out.extend(rest.remove(next));
    }
    out
}

/// The proxy variables and the certificate store of this machine, with the
/// environment that `variable` reads.
pub(super) fn settings(variable: &dyn Fn(&str) -> Option<OsString>) -> NetSettings {
    let variables = PROXY_VARIABLES
        .iter()
        .filter_map(|name| {
            let value = variable(name)?.into_string().ok()?;
            (!value.is_empty()).then(|| ((*name).to_owned(), value))
        })
        .collect();
    let named = variable("SSL_CERT_FILE").filter(|path| !path.is_empty());
    let mut store = Vec::new();
    if let Some(path) = named
        .map(PathBuf::from)
        .into_iter()
        .chain(CERTIFICATE_STORES.map(PathBuf::from))
        .find(|path| path.is_file())
        && let Ok(file) = File::open(path)
    {
        // A store that cannot be read to its end gives what was read. A
        // server that needs the rest is then not trusted.
        let _ = file.take(STORE_MAX).read_to_end(&mut store);
    }
    NetSettings { variables, store }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_without_a_route_leaves_time_for_the_next_one() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let here = listener.local_addr().unwrap();
        // A block of addresses for documentation, which nobody has.
        let nowhere = SocketAddr::from(([192, 0, 2, 1], here.port()));
        let (start, limit) = (Instant::now(), Duration::from_secs(4));
        let stream = first(vec![nowhere, here], start, limit).unwrap();
        assert_eq!(stream.peer_addr().unwrap(), here);
        assert!(start.elapsed() < limit, "{:?}", start.elapsed());
    }

    #[test]
    fn the_families_of_the_addresses_alternate() {
        let list = |names: &[&str]| -> Vec<SocketAddr> {
            names
                .iter()
                .map(|n| SocketAddr::new(n.parse().unwrap(), 80))
                .collect()
        };
        for (given, want) in [
            (vec![], vec![]),
            (vec!["10.0.0.1"], vec!["10.0.0.1"]),
            (
                vec!["::1", "::2", "::3", "10.0.0.1", "10.0.0.2"],
                vec!["::1", "10.0.0.1", "::2", "10.0.0.2", "::3"],
            ),
            (
                vec!["10.0.0.1", "10.0.0.2", "::1"],
                vec!["10.0.0.1", "::1", "10.0.0.2"],
            ),
        ] {
            assert_eq!(by_turns(list(&given).into_iter()), list(&want));
        }
    }

    #[test]
    fn settings_come_from_the_environment_and_the_first_store() {
        let dir = std::env::temp_dir().join(format!("rcl-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = dir.join("store.pem");
        std::fs::write(&store, "certificates").unwrap();
        let read = |file: PathBuf| {
            settings(&move |name| match name {
                "https_proxy" => Some("http://proxy:3128".into()),
                "NO_PROXY" => Some("".into()),
                "HTTP_PROXY" => Some("http://cgi".into()),
                "SSL_CERT_FILE" => Some(file.clone().into()),
                _ => None,
            })
        };
        let got = read(store);
        assert_eq!(
            got.variables,
            [("https_proxy".to_owned(), "http://proxy:3128".to_owned())]
        );
        assert_eq!(got.store, b"certificates");
        // A file that does not exist is passed over.
        assert_ne!(read(dir.join("missing.pem")).store, b"certificates");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

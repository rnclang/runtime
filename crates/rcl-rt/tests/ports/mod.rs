//! A port that refuses connections as long as a test needs it.

use std::io::{ErrorKind, Read};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::thread::sleep;
use std::time::Duration;

/// A port of 127.0.0.1 on which nothing listens. It is the port of the near
/// end of a connection that the value keeps open: the system refuses every
/// other connection to it, and gives the port to no server.
///
/// A socket that is only bound to a port keeps it too, but macOS does not
/// refuse a connection to that. It drops the request, and the client waits
/// for its limit.
pub struct ClosedPort {
    near: TcpStream,
    far: TcpStream,
    /// Its number.
    pub port: u16,
}

/// Takes a free port.
pub fn closed_port() -> ClosedPort {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let near = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (far, _) = listener.accept().unwrap();
    let port = near.local_addr().unwrap().port();
    ClosedPort { near, far, port }
}

impl ClosedPort {
    /// Opens the port: connections are taken from now on.
    #[allow(dead_code, reason = "each test file uses a part of this module")]
    pub fn listen(self) -> TcpListener {
        let ClosedPort {
            mut near,
            far,
            port,
        } = self;
        // The end that closes first keeps its port for a while. That is the
        // far one here.
        drop(far);
        assert_eq!(near.read(&mut [0]).unwrap(), 0, "the far end is closed");
        drop(near);
        for _ in 0..200 {
            match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                Err(e) if e.kind() == ErrorKind::AddrInUse => sleep(Duration::from_millis(5)),
                listener => return listener.unwrap(),
            }
        }
        panic!("another program took the port {port}");
    }
}

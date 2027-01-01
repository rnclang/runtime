//! A Linux loopback port that refuses connections until we listen on it.
//! Keep the same socket throughout the retry test. Closing a connection
//! and rebinding its source port races with other connections to local
//! servers. On macOS a bound socket can time out instead of refusing, so
//! the tests there keep the connected pair in `mod.rs`.

use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};

use socket2::{Domain, Socket, Type};

/// A loopback socket that reserves its port until dropped or made a listener.
pub struct ClosedPort {
    socket: Socket,
    /// The reserved port on 127.0.0.1.
    pub port: u16,
}

/// Bind an unused port that refuses connections until `ClosedPort::listen`.
pub fn closed_port() -> ClosedPort {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
    socket
        .bind(&SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into())
        .unwrap();
    let port = socket
        .local_addr()
        .unwrap()
        .as_socket_ipv4()
        .unwrap()
        .port();
    ClosedPort { socket, port }
}

impl ClosedPort {
    /// Consume the reservation and listen on the same socket without rebinding.
    pub fn listen(self) -> TcpListener {
        self.socket.listen(16).unwrap();
        self.socket.into()
    }
}

#[test]
fn the_same_port_refuses_twice_then_accepts_without_a_second_bind() {
    use std::io::ErrorKind;
    use std::net::TcpStream;
    use std::time::Duration;

    let closed = closed_port();
    let addr = (Ipv4Addr::LOCALHOST, closed.port).into();
    let connect = || TcpStream::connect_timeout(&addr, Duration::from_secs(2));
    for _ in 0..2 {
        assert_eq!(connect().unwrap_err().kind(), ErrorKind::ConnectionRefused);
        assert_eq!(
            TcpListener::bind(addr).unwrap_err().kind(),
            ErrorKind::AddrInUse
        );
    }

    // A replacement socket could never bind the address while this
    // duplicate still holds it. Listening on the original must work.
    let held = closed.socket.try_clone().unwrap();
    let listener = closed.listen();
    assert_eq!(listener.local_addr().unwrap(), addr);
    let client = connect().unwrap();
    assert_eq!(listener.accept().unwrap().1, client.local_addr().unwrap());
    drop(held);
}

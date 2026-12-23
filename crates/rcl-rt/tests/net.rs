//! The client of the network operations against servers that the tests
//! start on 127.0.0.1 (design/runtime.md, section 6; network.md, section
//! 3). No test needs another network.

mod servers;

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use rcl_rt::Code;
use rcl_rt::clock::{Clock, ManualClock, SystemClock, Timestamp, Watch};
use rcl_rt::host::local::Local;
use rcl_rt::host::{Failure, Machine, Network, Progress};
use rcl_rt::net::{Client, Content, Request, Url};
use servers::{
    Authority, NAMED, Proxy, Server, TestMachine, answer, closed_port, listen, through_ssh,
};

const LIMIT: Duration = Duration::from_secs(60);

/// What a request gave: the status, the headers and the body.
type Result = std::result::Result<(u16, Vec<(String, String)>, Vec<u8>), Failure>;

/// A request with the parts that a test sets.
struct Try<'a> {
    machine: &'a dyn Machine,
    url: String,
    method: &'a str,
    headers: &'a [(&'a str, &'a str)],
    ca: Option<&'a str>,
    limit: Duration,
    deadline: Option<Duration>,
    public: bool,
}

impl<'a> Try<'a> {
    fn get(machine: &'a dyn Machine, url: String) -> Try<'a> {
        Try {
            machine,
            url,
            method: "GET",
            headers: &[],
            ca: None,
            limit: LIMIT,
            deadline: None,
            public: true,
        }
    }

    fn send(self, body: Content<'_>) -> Result {
        self.send_at(&SystemClock::new(), body)
    }

    fn send_at(self, clock: &dyn Clock, body: Content<'_>) -> Result {
        let deadline = self
            .deadline
            .map(|d| clock.elapsed() + i64::try_from(d.as_nanos()).unwrap());
        let watch = Watch { clock, deadline };
        let headers: Vec<(String, String)> = self
            .headers
            .iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect();
        let url = Url::parse(&self.url).unwrap();
        let mut client = Client::new(self.machine, watch, self.ca, self.limit, self.public)?;
        let mut answer = client.send(Request {
            method: self.method,
            url: &url,
            headers: &headers,
            body,
        })?;
        let mut content = Vec::new();
        answer
            .body
            .read_to_end(&mut content)
            .map_err(|e| Failure::from_io(e).expect("an error of a body holds a failure"))?;
        Ok((answer.status, answer.headers, content))
    }
}

fn body(result: Result) -> String {
    String::from_utf8(result.unwrap().2).unwrap()
}

/// The code and the progress of a failure.
fn failed(result: Result) -> (Code, Progress, String) {
    let failure = result.unwrap_err();
    (failure.code, failure.progress, failure.message.to_string())
}

#[test]
fn a_request_has_the_headers_of_http_and_of_the_caller() {
    let server = Server::new(None, |_| answer(200, &[("X-A", "1"), ("x-a", "2")], b"hi"));
    let machine = TestMachine::default();
    let url = format!("http://127.0.0.1:{}/a b?q=1#part", server.port);
    let (status, headers, content) = Try::get(&machine, url.clone()).send(Content::None).unwrap();
    assert_eq!((status, content.as_slice()), (200, &b"hi"[..]));
    let pair = |n: &str, v: &str| (n.to_owned(), v.to_owned());
    assert_eq!(
        headers,
        [
            pair("content-length", "2"),
            pair("x-a", "1"),
            pair("x-a", "2")
        ]
    );

    // A header of the caller replaces the one of the client.
    Try {
        method: "POST",
        headers: &[("user-agent", "mine"), ("X-Token", "t"), ("host", "other")],
        ..Try::get(&machine, url)
    }
    .send(Content::Bytes(b"content"))
    .unwrap();
    let got = server.got();
    assert_eq!(got[0].line, "GET /a%20b?q=1 HTTP/1.1");
    assert_eq!(
        got[0].headers,
        [
            format!("Host: 127.0.0.1:{}", server.port).as_str(),
            "User-Agent: runcil",
            "Accept: */*",
            "Accept-Encoding: identity",
            "Connection: close",
        ]
    );
    assert_eq!(got[1].line, "POST /a%20b?q=1 HTTP/1.1");
    assert_eq!(
        got[1].headers,
        [
            "Accept: */*",
            "Accept-Encoding: identity",
            "Connection: close",
            "Content-Length: 7",
            "user-agent: mine",
            "X-Token: t",
            "host: other",
        ]
    );
    assert_eq!(got[1].body, b"content");
}

#[test]
fn a_body_has_a_length_or_is_sent_in_chunks() {
    let server = Server::new(None, |got| answer(200, &[], &got.body));
    let machine = TestMachine::default();
    let large: Vec<u8> = (0..300_000u32).map(|n| (n % 251) as u8).collect();
    let url = || format!("http://127.0.0.1:{}/", server.port);
    let post = |headers| Try {
        method: "POST",
        headers,
        ..Try::get(&machine, url())
    };
    // The body, the headers of the caller, and the two headers of the body.
    type Row<'a> = (
        bool,
        &'a [u8],
        &'a [(&'a str, &'a str)],
        [Option<&'a str>; 2],
    );
    let rows: [Row<'_>; 7] = [
        (false, b"", &[], [Some("0"), None]),
        (false, &large, &[], [Some("300000"), None]),
        (true, b"", &[], [None, Some("chunked")]),
        (true, &large, &[], [None, Some("chunked")]),
        (true, b"abc", &[("content-length", "3")], [Some("3"), None]),
        (
            false,
            b"abc",
            &[("transfer-encoding", "chunked")],
            [None, Some("chunked")],
        ),
        (false, b"abc", &[("Content-Length", "3")], [Some("3"), None]),
    ];
    for (stream, bytes, headers, want) in rows {
        let mut reader = bytes;
        let content = if stream {
            Content::Stream(&mut reader)
        } else {
            Content::Bytes(bytes)
        };
        let (_, _, echoed) = post(headers).send(content).unwrap();
        assert!(echoed == bytes, "{stream} {headers:?}");
        let got = server.got().pop().unwrap();
        assert_eq!(
            [
                got.header("content-length"),
                got.header("transfer-encoding")
            ],
            want
        );
    }
}

#[test]
fn a_source_that_fails_ends_the_request_with_its_failure() {
    struct Broken(u32);
    impl Read for Broken {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0 += 1;
            if self.0 > 2 {
                return Err(
                    Failure::new(Code::CONNECTION_LOST, Progress::Completed, "lost").into(),
                );
            }
            buf[0] = b'x';
            Ok(1)
        }
    }
    let server = Server::new(None, |_| answer(200, &[], b""));
    let url = format!("http://127.0.0.1:{}/", server.port);
    let result = Try {
        method: "POST",
        ..Try::get(&TestMachine::default(), url)
    }
    .send(Content::Stream(&mut Broken(0)));
    assert_eq!(
        failed(result),
        (Code::CONNECTION_LOST, Progress::Unknown, "lost".to_owned())
    );
    assert_eq!(server.got(), [], "the server got no whole request");
}

#[test]
fn the_end_of_an_answer_is_found() {
    let large = "y".repeat(200_000);
    let rows: Vec<(String, std::result::Result<&str, &str>)> = vec![
        ("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nabc".into(), Ok("ab")),
        ("HTTP/1.1 200 OK\r\nContent-Length: 2, 2\r\n\r\nabc".into(), Ok("ab")),
        ("HTTP/1.1 200 OK\r\n\r\nto the end".into(), Ok("to the end")),
        ("HTTP/1.0 200\r\n\r\nold".into(), Ok("old")),
        ("HTTP/1.1 204 No Content\r\n\r\nnot a body".into(), Ok("")),
        (
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nA: b\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nz".into(),
            Ok("z"),
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: Chunked\r\nContent-Length: 9\r\n\r\n3;ext=1\r\nabc\r\nA\r\n0123456789\r\n0\r\nTrailer: x\r\n\r\n".into(),
            Ok("abc0123456789"),
        ),
        (
            format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{large}\r\n0\r\n\r\n", large.len()),
            Ok(&large),
        ),
        ("".into(), Err("ended")),
        ("HTTP/1.1 200 OK\r\nContent-Le".into(), Err("ended")),
        ("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nabc".into(), Err("ended")),
        ("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nabc".into(), Err("ended")),
        ("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n".into(), Err("ended")),
        ("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n".into(), Err("ended")),
        ("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n+3\r\nabc\r\n0\r\n\r\n".into(), Err("a chunk has no size")),
        ("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nabc\r\n0\r\n\r\n".into(), Err("longer than its size")),
        (format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3;{large}"), Err("too long")),
        ("HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n".into(), Err("coding")),
        ("HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab".into(), Err("two lengths")),
        ("HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\nab".into(), Err("no number")),
        ("SSH-2.0-OpenSSH_9.9\r\n".into(), Err("not HTTP/1.1")),
        (format!("HTTP/1.1 200 OK\r\nA: {large}\r\n\r\n"), Err("larger than 64 KiB")),
        ("HTTP/1.1 100 Continue\r\n\r\n".repeat(5000), Err("larger than 64 KiB")),
        (format!("HTTP/1.1 200 OK\r\n{}\r\n", "A: b\r\n".repeat(101)), Err("not HTTP/1.1")),
    ];
    let machine = TestMachine::default();
    for (raw, want) in rows {
        let start: String = raw.chars().take(90).collect();
        let server = Server::new(None, move |_| raw.clone().into_bytes());
        let url = format!("http://127.0.0.1:{}/", server.port);
        let result = Try::get(&machine, url).send(Content::None);
        match want {
            Ok(want) => assert!(body(result) == want, "{start}"),
            Err(why) => {
                let (code, progress, message) = failed(result);
                assert_eq!(
                    (code, progress),
                    (Code::TRANSFER_INTERRUPTED, Progress::Unknown),
                    "{start}"
                );
                let why = if why == "ended" {
                    "the connection ended"
                } else {
                    why
                };
                assert!(message.contains(why), "{start}: {message}");
            }
        }
    }
}

#[test]
fn a_server_can_answer_before_it_has_the_whole_body() {
    let port = listen(|mut stream: TcpStream| {
        let mut head = [0; 64];
        let _ = stream.read(&mut head);
        stream.write_all(&answer(413, &[], b"large")).unwrap();
        // The client can still send without an error while nobody reads.
        thread::sleep(Duration::from_millis(200));
    });
    let result = Try {
        method: "POST",
        ..Try::get(&TestMachine::default(), format!("http://127.0.0.1:{port}/"))
    }
    .send(Content::Stream(&mut io::repeat(b'x').take(200_000_000)));
    // A reset can take the answer with it. Then the failure is the one of
    // a connection that ended.
    match result {
        Ok((status, _, _)) => assert_eq!(status, 413),
        Err(f) => assert_eq!(f.code, Code::TRANSFER_INTERRUPTED),
    }
}

#[test]
fn a_server_is_trusted_by_the_store_or_by_ca() {
    let (ours, other) = (Authority::new(), Authority::new());
    let broken = format!(
        "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\ntext\n{}",
        ours.pem
    );
    // The certificate of the server, the store of the machine, `ca`, and
    // the reason if the server is not trusted.
    type Row<'a> = (&'a str, i32, &'a str, Option<&'a str>, Option<&'a str>);
    let rows: [Row<'_>; 9] = [
        ("localhost", 2099, &ours.pem, None, None),
        ("localhost", 2099, &broken, None, None),
        ("localhost", 2099, "", Some(&ours.pem), None),
        ("localhost", 2099, &other.pem, Some(&ours.pem), None),
        ("localhost", 2099, "", None, Some("leads to no certificate")),
        (
            "localhost",
            2099,
            &ours.pem,
            Some(&other.pem),
            Some("leads to no certificate"),
        ),
        (
            "localhost",
            2099,
            &ours.pem,
            Some("no certificate"),
            Some("leads to no certificate"),
        ),
        (
            "other.example",
            2099,
            &ours.pem,
            None,
            Some("not for the name of the server"),
        ),
        ("localhost", 2020, &ours.pem, None, Some("expired")),
    ];
    for (name, until, store, ca, untrusted) in rows {
        let server = Server::new(Some(ours.server(name, until)), |got| {
            answer(200, &[], &got.body)
        });
        let machine = TestMachine::default().trusting(store);
        let url = format!("https://localhost:{}/", server.port);
        let result = Try {
            method: "POST",
            ca,
            ..Try::get(&machine, url)
        }
        .send(Content::Bytes(b"over TLS"));
        match untrusted {
            None => assert_eq!(body(result), "over TLS"),
            Some(why) => {
                let (code, progress, message) = failed(result);
                assert_eq!(
                    (code, progress),
                    (Code::SERVER_NOT_TRUSTED, Progress::NotStarted)
                );
                assert!(message.contains(why), "{message}");
                assert_eq!(server.got(), [], "nothing was sent");
            }
        }
    }
}

#[test]
fn a_certificate_is_verified_at_the_time_of_the_clock() {
    let authority = Authority::new();
    let server = Server::new(Some(authority.server("localhost", 2030)), |_| {
        answer(200, &[], b"ok")
    });
    let machine = TestMachine::default();
    for (secs, trusted) in [(1_800_000_000, true), (2_000_000_000, false)] {
        let clock = ManualClock::new(Timestamp { secs, nanos: 0 });
        let result = Try {
            ca: Some(&authority.pem),
            ..Try::get(&machine, format!("https://localhost:{}/", server.port))
        }
        .send_at(&clock, Content::None);
        assert_eq!(result.is_ok(), trusted);
    }
}

#[test]
fn a_tls_answer_that_is_cut_is_interrupted() {
    let authority = Authority::new();
    let config = authority.server("localhost", 2099);
    let port = listen(move |stream| {
        let tls = rustls::ServerConnection::new(config.clone()).unwrap();
        let mut stream = rustls::StreamOwned::new(tls, stream);
        let _ = stream.read(&mut [0; 1024]);
        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\nhalf").unwrap();
        // The connection closes without the end of TLS.
    });
    let result = Try {
        ca: Some(&authority.pem),
        ..Try::get(
            &TestMachine::default(),
            format!("https://localhost:{port}/"),
        )
    }
    .send(Content::None);
    let (code, progress, _) = failed(result);
    assert_eq!(
        (code, progress),
        (Code::TRANSFER_INTERRUPTED, Progress::Unknown)
    );
}

#[test]
fn a_request_goes_through_the_proxy_of_the_machine() {
    // "me:pa:ss" in base64.
    const LOGIN: &str = "Basic bWU6cGE6c3M=";
    let authority = Authority::new();
    let secure = Server::new(Some(authority.server(NAMED, 2099)), |_| {
        answer(200, &[], b"by the server")
    });
    let plain = Server::new(None, |_| answer(200, &[], b"by the server"));
    // The login that the proxy asks for, the login in its address, and
    // whether the proxy takes the request.
    for (asked, login, taken) in [
        (None, "", true),
        (None, "me:pa%3Ass@", true),
        (Some(LOGIN), "me:pa%3Ass@", true),
        (Some(LOGIN), "me:secret@", false),
        (Some(LOGIN), "", false),
    ] {
        let proxy = Proxy::new(asked);
        let address = format!("http://{login}127.0.0.1:{}", proxy.port);
        let machine = TestMachine::with(&[("all_proxy", &address)]).trusting(&authority.pem);
        for (url, want) in [
            (
                format!("https://{NAMED}:{}/s", secure.port),
                "by the server",
            ),
            (format!("http://{NAMED}:{}/p?q", plain.port), "by the proxy"),
        ] {
            let result = Try::get(&machine, url).send(Content::None);
            if taken {
                assert_eq!(body(result), want);
            } else {
                let (code, progress, message) = failed(result);
                assert_eq!(
                    (code, progress),
                    (Code::SERVER_UNREACHABLE, Progress::NotStarted)
                );
                assert!(
                    message.contains("proxy") && !message.contains("secret"),
                    "{message}"
                );
            }
        }
        let got = proxy.got();
        assert_eq!(
            got[0].line,
            format!("CONNECT {NAMED}:{} HTTP/1.1", secure.port)
        );
        assert_eq!(
            got[1].line,
            format!("GET http://{NAMED}:{}/p?q HTTP/1.1", plain.port)
        );
        for request in &got {
            assert_eq!(
                request.header("proxy-authorization").is_some(),
                !login.is_empty()
            );
        }
    }
    // The login of the proxy goes to the proxy alone.
    for request in secure.got() {
        assert_eq!(request.header("proxy-authorization"), None);
    }
    assert_eq!(plain.got(), [], "every plain request went to the proxy");
}

#[test]
fn a_proxy_that_cannot_be_used_is_not_passed_over() {
    let server = Server::new(None, |_| answer(200, &[], b"direct"));
    let url = format!("http://{NAMED}:{}/", server.port);
    let nobody = closed_port();
    let closed = format!("http://127.0.0.1:{}", nobody.port);
    let tunnel = Server::new(None, |_| answer(403, &[], b""));
    let refusing = format!("http://127.0.0.1:{}", tunnel.port);
    for (proxy, url, why) in [
        ("socks5://me:secret@127.0.0.1:1", url.as_str(), "scheme"),
        (&closed, &url, "was not reached"),
        (&refusing, &format!("https://{NAMED}:1/"), "status 403"),
    ] {
        let machine = TestMachine::with(&[("all_proxy", proxy)]);
        let (code, progress, message) =
            failed(Try::get(&machine, url.to_owned()).send(Content::None));
        assert_eq!(
            (code, progress),
            (Code::SERVER_UNREACHABLE, Progress::NotStarted)
        );
        assert!(
            message.contains(why) && !message.contains("secret"),
            "{message}"
        );
    }
    assert_eq!(server.got(), []);
    // no_proxy names the server.
    let machine = TestMachine::with(&[("all_proxy", &closed), ("no_proxy", NAMED)]);
    assert_eq!(body(Try::get(&machine, url).send(Content::None)), "direct");
}

#[test]
fn the_machine_itself_is_reached_without_a_proxy() {
    let authority = Authority::new();
    let plain = Server::new(None, |_| answer(200, &[], b"direct"));
    let secure = Server::new(Some(authority.server("localhost", 2099)), |_| {
        answer(200, &[], b"direct")
    });
    let proxy = Proxy::new(None);
    let working = format!("http://127.0.0.1:{}", proxy.port);
    // A proxy that cannot be used does not matter either.
    for address in [working.as_str(), "socks5://127.0.0.1:1"] {
        let machine = TestMachine::with(&[
            ("http_proxy", address),
            ("https_proxy", address),
            ("all_proxy", address),
        ])
        .trusting(&authority.pem);
        for url in [
            format!("http://localhost:{}/", plain.port),
            format!("http://127.0.0.1:{}/", plain.port),
            format!("https://localhost:{}/", secure.port),
        ] {
            let result = Try::get(&machine, url.clone()).send(Content::None);
            assert_eq!(body(result), "direct", "{url} {address}");
        }
    }
    assert_eq!(proxy.got(), []);
}

#[test]
fn a_server_that_is_not_reached_did_not_get_the_request() {
    let silent = listen(|stream| {
        thread::sleep(3 * LIMIT);
        drop(stream);
    });
    let closing = listen(drop);
    let nobody = closed_port();
    let short = Duration::from_millis(300);
    for (url, limit, why) in [
        (
            format!("http://127.0.0.1:{}/", nobody.port),
            LIMIT,
            // An ssh server does not say why a connection failed.
            if through_ssh() {
                "cannot connect to it"
            } else {
                "refused"
            },
        ),
        ("http://name.invalid/".to_owned(), LIMIT, "was not reached"),
        // It accepts the connection and does not speak TLS.
        (
            format!("https://127.0.0.1:{silent}/"),
            short,
            "connectTimeout",
        ),
        (
            format!("https://127.0.0.1:{closing}/"),
            LIMIT,
            "no TLS connection",
        ),
    ] {
        let start = Instant::now();
        let result = Try {
            limit,
            ..Try::get(&TestMachine::default(), url.clone())
        }
        .send(Content::None);
        let (code, progress, message) = failed(result);
        assert_eq!(
            (code, progress),
            (Code::SERVER_UNREACHABLE, Progress::NotStarted),
            "{url}"
        );
        assert!(message.contains(why), "{url}: {message}");
        assert!(start.elapsed() < LIMIT, "{url}");
    }
}

#[test]
fn a_deadline_and_a_cancellation_end_a_request() {
    // Each server says when it has a request, and then never ends.
    let (has, mut requests) = mpsc::channel();
    let server = |start: &'static [u8]| {
        let has = has.clone();
        listen(move |mut stream| {
            let _ = stream.read(&mut [0; 1024]);
            let _ = stream.write_all(start);
            let _ = has.send(());
            thread::sleep(3 * LIMIT);
        })
    };
    let silent = server(b"");
    let half = server(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nhalf");
    for (port, cancel) in [(silent, false), (silent, true), (half, false), (half, true)] {
        let mut clock = ManualClock::new(Timestamp::default());
        if cancel {
            clock = clock.canceling_at(1);
        }
        let (clock, requests) = (&clock, &mut requests);
        let (result, took) = thread::scope(|scope| {
            let stopper = scope.spawn(move || {
                let _ = requests.recv_timeout(LIMIT);
                clock.advance(1);
                Instant::now()
            });
            let result = Try {
                deadline: (!cancel).then_some(Duration::from_nanos(1)),
                ..Try::get(&TestMachine::default(), format!("http://127.0.0.1:{port}/"))
            }
            .send_at(clock, Content::None);
            let ended = Instant::now();
            let stopped = stopper.join().unwrap();
            (result, ended.saturating_duration_since(stopped))
        });
        let code = if cancel {
            Code::CANCELED
        } else {
            Code::TIMEOUT
        };
        let (got, progress, _) = failed(result);
        assert_eq!((got, progress), (code, Progress::Unknown));
        assert!(took < LIMIT, "{took:?}");
    }
}

#[test]
fn a_message_names_a_server_only_if_its_url_is_public() {
    let authority = Authority::new();
    let server = Server::new(Some(authority.server("other", 2099)), |_| Vec::new());
    let refusing = Server::new(None, |_| answer(403, &[], b""));
    let proxy = format!("127.0.0.1:{}", refusing.port);
    let direct = TestMachine::default().trusting(&authority.pem);
    let through = TestMachine::with(&[("https_proxy", &proxy)]);
    let closed = closed_port();
    for (machine, url, host) in [
        (
            &direct,
            format!("https://localhost:{}/token", server.port),
            "localhost",
        ),
        (
            &direct,
            format!("https://localhost:{}/token", closed.port),
            "localhost",
        ),
        (
            &direct,
            "http://localhost.invalid/token".to_owned(),
            "localhost.invalid",
        ),
        (&through, format!("https://{NAMED}:1/token"), NAMED),
    ] {
        for public in [true, false] {
            let (_, _, message) = failed(
                Try {
                    public,
                    ..Try::get(machine, url.clone())
                }
                .send(Content::None),
            );
            assert_eq!(message.contains(host), public, "{message}");
            assert!(!message.contains("token"), "{message}");
        }
    }
}

#[test]
fn the_machine_of_the_program_opens_connections() {
    let port = listen(|mut stream| {
        let mut buf = [0; 4];
        stream.read_exact(&mut buf).unwrap();
        stream.write_all(&buf).unwrap();
    });
    let clock = SystemClock::new();
    let watch = Watch {
        clock: &clock,
        deadline: None,
    };
    // `localhost` can have an IPv6 address on which nothing listens.
    let mut connection = Local.connect("localhost", port, LIMIT, &watch).unwrap();
    connection.write_all(b"ping").unwrap();
    let mut got = Vec::new();
    let end = Instant::now() + LIMIT;
    while Instant::now() < end {
        let mut buf = [0; 8];
        match connection.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) => assert_eq!(e.kind(), io::ErrorKind::WouldBlock),
        }
    }
    assert_eq!(got, b"ping");

    clock.canceler().request();
    let failure = Local
        .connect("localhost", port, LIMIT, &watch)
        .err()
        .unwrap();
    assert_eq!(
        (failure.code, failure.progress),
        (Code::CANCELED, Progress::NotStarted)
    );
}

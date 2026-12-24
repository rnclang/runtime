//! The network operations against servers that the tests start on 127.0.0.1
//! (network.md). The engine runs each operation as the only step of a
//! scenario on the machine of the test, whose `exec` fails the test. No
//! test needs another network.

mod servers;

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rcl_rt::clock::{Clock, ManualClock, SystemClock, Timestamp};
use rcl_rt::engine::mode::{DryRun, Mode, Run};
use rcl_rt::engine::{
    Env, Expr, Invocation, Level, Operation, Part, Policy, Program, RESULT_SLOT, RunInfo, Scenario,
    Sequence, Settings, Step,
};
use rcl_rt::event::{Event, Position, Sink, StepState};
use rcl_rt::host::Machine;
use rcl_rt::op::{
    HTTP_CHECK, HTTP_DELETE, HTTP_GET, HTTP_PATCH, HTTP_POST, HTTP_PUT, NET_CHECK, NET_DOWNLOAD,
    NET_UPLOAD,
};
use rcl_rt::value::{Type, Value, notation};
use rcl_rt::{Code, Pos};
use servers::{Authority, Got, Server, TestMachine, answer, closed_port, listen};

/// The digest of the text `one`.
const ONE: &str = "7692c3ad3540bb803c020b3aee66cd8887123234ea0c6e7143c0add73ff431ed";

/// A directory of its own for a test, removed at the end.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("rcl-net-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        Scratch(dir)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }

    fn put(&self, name: &str, content: &str, mode: u32) -> String {
        let path = self.path(name);
        fs::write(&path, content).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    /// The names of all entries.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn mode(path: &str) -> u32 {
    fs::metadata(path).unwrap().mode() & 0o7777
}

/// One invocation: the argument at index `i` has the line `i + 2`, so the
/// line of an error names the argument; the operation is on line 1.
struct Call {
    inv: Invocation,
    args: u32,
}

fn call(op: &'static dyn Operation) -> Call {
    Call {
        inv: Invocation::new(op, Pos(0)),
        args: 0,
    }
}

impl Call {
    fn value(mut self, name: &str, value: Value, level: Level) -> Call {
        self.args += 1;
        let expr = Expr::new(Pos(self.args), move |_, _| Ok(value.clone())).level(level);
        self.inv = self.inv.arg(name, expr).unwrap();
        self
    }

    /// An argument with a text.
    fn text(self, name: &str, value: impl AsRef<str>) -> Call {
        self.value(name, Value::str(value.as_ref()), Level::Public)
    }

    /// An argument with a value in the notation of values.md, section 16.
    fn arg(self, name: &str, value: &str) -> Call {
        let value = notation::read(value, &Type::Any).unwrap_or_else(|e| panic!("{value}: {e:?}"));
        self.value(name, value, Level::Public)
    }

    fn headers(self, headers: &[(&str, &str)]) -> Call {
        let entries = headers
            .iter()
            .map(|(n, v)| (Value::str(n), Value::str(v)))
            .collect();
        self.value("headers", Value::map(entries).unwrap(), Level::Public)
    }

    /// Says that only these keys of the last argument are not public.
    fn parts(mut self, keys: &[&str]) -> Call {
        let parts = keys.iter().map(|k| Part::Key((*k).to_owned())).collect();
        self.inv = self.inv.parts(parts);
        self
    }

    /// Marks these fields of the result as sensitive.
    /// The property `sensitive: true`.
    fn private(mut self) -> Call {
        self.inv = self.inv.private();
        self
    }

    fn sensitive(mut self, fields: &[&str]) -> Call {
        let fields = fields.iter().map(|f| (*f).to_owned()).collect();
        self.inv = self.inv.sensitive(fields);
        self
    }

    fn policy(mut self, policy: Policy, value: Value) -> Call {
        let expr = Expr::new(Pos(0), move |_, _| Ok(value.clone()));
        self.inv = self.inv.policy(policy, expr);
        self
    }

    fn attempts(self, n: i64) -> Call {
        self.policy(Policy::Attempts, Value::int(n))
    }

    fn run(self, machine: &dyn Machine) -> Ran {
        run(self.inv, machine, &Run)
    }

    fn dry_run(self, machine: &dyn Machine) -> Ran {
        run(self.inv, machine, &DryRun)
    }
}

/// What the step did: the code, the line and the message of the error of
/// the run, the result of the step, and its state in a dry run.
struct Ran {
    error: Option<(Code, u32, String)>,
    result: Value,
    state: Option<StepState>,
}

impl Ran {
    fn code(&self) -> Option<Code> {
        self.error.as_ref().map(|e| e.0)
    }

    /// The fields of the result, in the notation, with a space between them.
    fn fields(&self, names: &str) -> String {
        let record = self.result.as_record().expect("a result");
        names
            .split(' ')
            .map(|name| record.field(name).map_or("-".to_owned(), notation::write))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[derive(Default)]
struct Recorder {
    result: Option<Value>,
    state: Option<StepState>,
}

impl Sink for Recorder {
    fn event(&mut self, event: &Event<'_>) {
        if let Event::Finished { result, dry, .. } = event {
            self.result = Some((*result).clone());
            self.state = dry.state;
        }
    }
}

fn run(inv: Invocation, machine: &dyn Machine, mode: &dyn Mode) -> Ran {
    run_at(inv, machine, mode, &SystemClock::new())
}

fn run_at(inv: Invocation, machine: &dyn Machine, mode: &dyn Mode, clock: &dyn Clock) -> Ran {
    let program = Program {
        positions: (1..=12).map(|l| Position::new("main.rcl", l, 1)).collect(),
        scenario: Scenario {
            params: vec![],
            seq: Sequence::new(0, vec![Step::Invoke(inv)]),
        },
    };
    let mut sink = Recorder::default();
    let result = rcl_rt::engine::run(
        &program,
        &mut Env {
            clock,
            sink: &mut sink,
            mode,
            target: machine,
            provider: &rcl_rt::session::Direct::default(),
            settings: Settings::default(),
            terminal: &rcl_rt::terminal::NoTerminal,
            run: RunInfo::default(),
        },
        vec![],
    );
    Ran {
        error: result.error.map(|e| {
            (
                e.code,
                e.at.expect("a position").line,
                e.message.to_string(),
            )
        }),
        result: sink.result.expect("a finished event"),
        state: sink.state,
    }
}

fn url(server: &Server, path: &str) -> String {
    format!("http://127.0.0.1:{}{path}", server.port)
}

/// A server that answers every request with `status` and `body`.
fn always(status: u16, body: &'static str) -> Server {
    Server::new(None, move |_| answer(status, &[], body.as_bytes()))
}

fn lines(server: &Server) -> Vec<String> {
    server.got().into_iter().map(|got| got.line).collect()
}

/// A server that closes the first `n` connections after the request, and
/// then answers with `one`.
fn cutting(n: usize) -> Server {
    let seen = AtomicUsize::new(0);
    Server::new(None, move |_| {
        if seen.fetch_add(1, Ordering::SeqCst) < n {
            b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\no".to_vec()
        } else {
            answer(200, &[], b"one")
        }
    })
}

#[test]
fn each_request_has_its_method_and_gives_the_answer() {
    let server = Server::new(None, |_| {
        answer(201, &[("X-A", "1"), ("x-a", "2"), ("Kind", "k")], b"a\xffb")
    });
    let machine = TestMachine::default();
    // The operation, its body, `changed`, and what the server got.
    type Row = (
        &'static dyn Operation,
        Option<&'static str>,
        &'static str,
        &'static str,
        &'static [u8],
    );
    let rows: [Row; 6] = [
        (&HTTP_GET, None, "false", "GET", b""),
        (
            &HTTP_POST,
            Some("\"\u{e9}\""),
            "null",
            "POST",
            "\u{e9}".as_bytes(),
        ),
        (
            &HTTP_PUT,
            Some("{\"$bytes\":\"AP8=\"}"),
            "null",
            "PUT",
            b"\0\xff",
        ),
        (&HTTP_PATCH, Some("\"\""), "null", "PATCH", b""),
        (&HTTP_POST, None, "null", "POST", b""),
        (&HTTP_DELETE, None, "null", "DELETE", b""),
    ];
    for (i, (op, body, changed, method, sent)) in rows.into_iter().enumerate() {
        let mut call = call(op).text("url", url(&server, "/x?y"));
        if let Some(body) = body {
            call = call.arg("body", body);
        }
        let ran = call.run(&machine);
        assert_eq!(ran.error, None, "{method}");
        assert_eq!(
            ran.fields("outcome changed statusCode headers body"),
            format!(
                "\"completed\" {changed} 201 {{\"$map\":{{\"content-length\":\"3\",\"kind\":\"k\",\"x-a\":\"1, 2\"}}}} \"a\u{fffd}b\""
            ),
            "{method}"
        );
        let got = &server.got()[i];
        assert_eq!(got.line, format!("{method} /x?y HTTP/1.1"));
        assert_eq!(got.body, sent, "{method}");
        // Only a method without `body` leaves the length out.
        let length = op.info().arg_index("body").map(|_| sent.len().to_string());
        assert_eq!(got.header("content-length"), length.as_deref(), "{method}");
    }
}

#[test]
fn the_status_decides_unless_failed_when_does() {
    let machine = TestMachine::default();
    let not_found = || {
        // failedWhen: result.statusCode != 404
        Expr::new(Pos(0), |_, frame| {
            let status = frame
                .get(0, RESULT_SLOT)
                .as_record()
                .and_then(|r| r.field("statusCode"))
                .and_then(Value::as_int);
            Ok(Value::bool(status != Some(404)))
        })
    };
    // The status, `expect`, and whether the operation succeeds.
    for (status, expect, success) in [
        (200, None, true),
        (299, None, true),
        (300, None, false),
        (404, None, false),
        (404, Some(404), true),
        (200, Some(201), false),
        (302, Some(302), true),
    ] {
        let server = always(status, "text");
        for (op, more) in [
            (&HTTP_GET as &'static dyn Operation, " \"text\""),
            (&HTTP_POST, " \"text\""),
            (&HTTP_CHECK, ""),
        ] {
            let mut call = call(op).text("url", url(&server, "/"));
            if let Some(expect) = expect {
                call = call.arg("expect", &i64::to_string(&expect));
            }
            let ran = call.run(&machine);
            let name = format!("{} {status} {expect:?}", op.info().name);
            let code = (!success).then_some(Code::UNACCEPTED_STATUS);
            assert_eq!(ran.code(), code, "{name}");
            let fields = if more.is_empty() {
                "outcome statusCode"
            } else {
                "outcome statusCode body"
            };
            assert_eq!(
                ran.fields(fields),
                format!("\"completed\" {status}{more}"),
                "{name}"
            );
        }
        let mut call = call(&HTTP_GET).text("url", url(&server, "/"));
        call.inv = call.inv.policy(Policy::FailedWhen, not_found());
        let ran = call.run(&machine);
        let code = (status != 404).then_some(Code::CONDITION_FAILED);
        assert_eq!(ran.code(), code, "{status}");
    }
}

#[test]
fn an_answer_larger_than_max_body_leaves_its_body_out() {
    let machine = TestMachine::default();
    for (status, max, code, body) in [
        (200, "5", None, "\"12345\""),
        (200, "4", Some(Code::DATA_TOO_LARGE), "{\"$missing\":true}"),
        (200, "0", Some(Code::DATA_TOO_LARGE), "{\"$missing\":true}"),
        (404, "4", Some(Code::DATA_TOO_LARGE), "{\"$missing\":true}"),
        (404, "5", Some(Code::UNACCEPTED_STATUS), "\"12345\""),
    ] {
        let server = always(status, "12345");
        let ran = call(&HTTP_GET)
            .text("url", url(&server, "/"))
            .arg("maxBody", max)
            .run(&machine);
        assert_eq!(ran.code(), code, "{status} {max}");
        assert_eq!(
            ran.fields("outcome statusCode headers body"),
            format!("\"completed\" {status} {{\"$map\":{{\"content-length\":\"5\"}}}} {body}")
        );
    }
}

/// A server that sends `/N` on to `/N-1` and answers `/0` with `end`.
fn chain(status: u16) -> Server {
    Server::new(None, move |got| {
        let path = got.line.split(' ').nth(1).unwrap();
        match path.trim_start_matches('/').parse::<u32>() {
            Ok(n) if n > 0 => answer(status, &[("Location", &(n - 1).to_string())], b"on"),
            _ => answer(200, &[], b"end"),
        }
    })
}

#[test]
fn only_a_get_follows_redirections_up_to_its_limit() {
    let machine = TestMachine::default();
    for status in [301, 302, 303, 307, 308] {
        let server = chain(status);
        let ran = call(&HTTP_GET)
            .text("url", url(&server, "/2"))
            .run(&machine);
        assert_eq!(ran.fields("statusCode body"), "200 \"end\"", "{status}");
        assert_eq!(server.got().len(), 3);
    }
    let server = chain(302);
    type Row = (
        &'static dyn Operation,
        &'static str,
        Option<&'static str>,
        &'static str,
        usize,
    );
    let rows: [Row; 7] = [
        (&HTTP_GET, "/10", None, "200", 11),
        (&HTTP_GET, "/11", None, "302", 11),
        (&HTTP_GET, "/3", Some("2"), "302", 3),
        (&HTTP_GET, "/1", Some("0"), "302", 1),
        (&HTTP_POST, "/1", None, "302", 1),
        (&HTTP_DELETE, "/1", None, "302", 1),
        (&HTTP_CHECK, "/1", None, "302", 1),
    ];
    let mut before = 0;
    for (op, path, redirects, status, requests) in rows {
        let mut call = call(op).text("url", url(&server, path));
        if let Some(redirects) = redirects {
            call = call.arg("redirects", redirects);
        }
        let ran = call.run(&machine);
        let name = format!("{} {path} {redirects:?}", op.info().name);
        assert_eq!(ran.fields("statusCode"), status, "{name}");
        let code = (status != "200").then_some(Code::UNACCEPTED_STATUS);
        assert_eq!(ran.code(), code, "{name}");
        let got = server.got().len();
        assert_eq!(got - before, requests, "{name}");
        before = got;
    }

    // A request with a body is never sent again, so the body stays at the
    // first server.
    let s = Scratch::new("bodies");
    let file = s.put("file", "body", 0o600);
    for status in [301, 302, 303, 307, 308] {
        let server = chain(status);
        let to = url(&server, "/1");
        for request in [
            call(&HTTP_POST).text("url", &to).text("body", "body"),
            call(&HTTP_PUT).text("url", &to).text("body", "body"),
            call(&HTTP_PATCH).text("url", &to).text("body", "body"),
            call(&NET_UPLOAD).text("path", &file).text("to", &to),
        ] {
            let ran = request.run(&machine);
            assert_eq!(ran.fields("statusCode"), status.to_string());
        }
        assert_eq!(lines(&server).len(), 4, "{status}");
    }
}

/// The message of a redirection that is not followed says why, and quotes
/// nothing of the answer (network.md, section 4.3).
#[test]
fn a_redirection_that_is_not_followed_says_why() {
    let machine = TestMachine::default();
    for op in [&HTTP_GET as &'static dyn Operation, &NET_DOWNLOAD] {
        // The header `Location`, the argument `redirects`, and a word of the
        // reason.
        for (location, redirects, why) in [
            (None, "10", "no header Location"),
            (Some("ftp://secret/"), "10", "scheme"),
            (Some("http://secret:x/"), "10", "port"),
            (Some("http://secret@127.0.0.1/"), "10", "user name"),
            (Some("/secret"), "0", "redirects"),
        ] {
            let s = Scratch::new("reasons");
            let server = Server::new(None, move |_| {
                let headers: Vec<_> = location.iter().map(|to| ("Location", *to)).collect();
                answer(302, &headers, b"")
            });
            let mut call = call(op)
                .text("url", url(&server, "/"))
                .arg("redirects", redirects);
            if op.info().name == "net.download" {
                call = call.text("to", s.path("file"));
            }
            let (code, _, message) = call.run(&machine).error.unwrap();
            let name = format!("{} {location:?}: {message}", op.info().name);
            assert_eq!(code, Code::UNACCEPTED_STATUS, "{name}");
            assert!(message.contains("302") && message.contains(why), "{name}");
            assert!(!message.contains("secret"), "{name}");
            assert_eq!(server.got().len(), 1, "{name}");
        }
    }
    // An answer that is no redirection has no such reason.
    let server = always(404, "");
    let ran = call(&HTTP_GET).text("url", url(&server, "/")).run(&machine);
    assert!(ran.error.unwrap().2.ends_with("the status 404"));
}

/// Nobody verifies what comes over `http`, so a server with a verified
/// certificate cannot send a request there (network.md, section 4.3).
#[test]
fn a_redirection_does_not_leave_https() {
    let authority = Authority::new();
    let machine = TestMachine::default().trusting(&authority.pem);
    let plain = always(200, "plain");
    let to = url(&plain, "/x");
    let secure = Server::new(Some(authority.server("localhost", 2099)), move |got| {
        if got.line.contains(" /down ") {
            answer(302, &[("Location", &to)], b"down")
        } else {
            answer(200, &[], b"secure")
        }
    });
    let port = secure.port;
    // A server on http that sends every request to the server on https.
    let up = Server::new(None, move |got| {
        let path = got.line.split(' ').nth(1).unwrap();
        let to = format!("https://localhost:{port}{path}");
        answer(302, &[("Location", &to)], b"")
    });
    for (start, end) in [
        (format!("https://localhost:{port}/down"), None),
        (url(&up, "/down"), None),
        (url(&up, "/up"), Some("secure")),
    ] {
        let got = call(&HTTP_GET).text("url", &start).run(&machine);
        let s = Scratch::new("https");
        let file = s.path("file");
        let stored = call(&NET_DOWNLOAD)
            .text("url", &start)
            .text("to", &file)
            .run(&machine);
        match end {
            Some(end) => {
                assert_eq!(got.fields("statusCode body"), format!("200 \"{end}\""));
                assert_eq!(std::fs::read_to_string(&file).unwrap(), end);
            }
            None => {
                assert_eq!(got.fields("statusCode body"), "302 \"down\"", "{start}");
                for ran in [got, stored] {
                    let (code, _, message) = ran.error.unwrap();
                    assert_eq!(code, Code::UNACCEPTED_STATUS, "{start}");
                    assert!(message.contains("from https to http"), "{message}");
                }
                assert!(!std::path::Path::new(&file).exists());
            }
        }
    }
    let expected = call(&HTTP_GET)
        .text("url", format!("https://localhost:{port}/down"))
        .arg("expect", "302")
        .run(&machine);
    assert_eq!(expected.error, None);
    assert_eq!(plain.got(), []);
}

/// The values of the headers `Authorization`, `Cookie`, `X-Other` and
/// `Host` that a server got.
fn credentials(got: &Got) -> [Option<String>; 4] {
    ["authorization", "cookie", "x-other", "host"].map(|n| got.header(n).map(str::to_owned))
}

#[test]
fn credentials_stay_at_the_first_server() {
    let machine = TestMachine::default();
    let some = |text: &str| Some(text.to_owned());
    // The base64 text of `me:pass`.
    let basic = "Basic bWU6cGFzcw==";
    for op in [&HTTP_GET as &'static dyn Operation, &NET_DOWNLOAD] {
        let s = Scratch::new("credentials");
        let other = always(200, "one");
        let to = url(&other, "/stolen");
        let first = Server::new(None, move |got| {
            if got.line.starts_with("GET /home ") {
                answer(200, &[], b"home")
            } else if got.line.starts_with("GET /in ") {
                answer(302, &[("Location", "/home")], b"")
            } else {
                answer(302, &[("Location", &to)], b"")
            }
        });
        let send = |path: &str, login: bool, authorization: bool| {
            let mut headers = vec![("Cookie", "c=1"), ("X-Other", "x"), ("host", "name")];
            if authorization {
                headers.push(("AUTHORIZATION", "Bearer t"));
            }
            let mut call = call(op).text("url", url(&first, path)).headers(&headers);
            if login {
                call = call.text("user", "me").text("password", "pass");
            }
            if op.info().name == "net.download" {
                call = call.text("to", s.path("file"));
            }
            assert_eq!(call.run(&machine).error, None, "{path}");
        };
        send("/in", true, false);
        send("/out", true, false);
        send("/out", true, true);
        let firsts: Vec<_> = first.got().iter().map(credentials).collect();
        let at_home = [some(basic), some("c=1"), some("x"), some("name")];
        let bearer = [some("Bearer t"), some("c=1"), some("x"), some("name")];
        assert_eq!(
            firsts,
            [at_home.clone(), at_home.clone(), at_home, bearer],
            "{}",
            op.info().name
        );
        let others: Vec<_> = other.got().iter().map(credentials).collect();
        let host = Some(format!("127.0.0.1:{}", other.port));
        let stranger = [None, None, some("x"), host];
        assert_eq!(others, [stranger.clone(), stranger], "{}", op.info().name);
    }
}

/// `user` replaces the login of a URL, and `password` alone its password
/// (network.md, section 4.2).
#[test]
fn a_login_comes_from_the_url_and_the_arguments() {
    let machine = TestMachine::default();
    // The login in the URL, the arguments, and what the server gets.
    type Row = (
        &'static str,
        Option<&'static str>,
        Option<&'static str>,
        Option<&'static str>,
    );
    let rows: [Row; 9] = [
        ("", None, None, None),
        // me:pass
        ("me:pass@", None, None, Some("Basic bWU6cGFzcw==")),
        ("me@", None, Some("pass"), Some("Basic bWU6cGFzcw==")),
        ("me:old@", None, Some("pass"), Some("Basic bWU6cGFzcw==")),
        (
            "you:x@",
            Some("me"),
            Some("pass"),
            Some("Basic bWU6cGFzcw=="),
        ),
        // you:
        ("me:pass@", Some("you"), None, Some("Basic eW91Og==")),
        ("", Some("you"), None, Some("Basic eW91Og==")),
        // :pass
        ("", None, Some("pass"), Some("Basic OnBhc3M=")),
        // m e:p:w
        ("m%20e:p%3Aw@", None, None, Some("Basic bSBlOnA6dw==")),
    ];
    for op in [&HTTP_GET as &'static dyn Operation, &HTTP_POST, &HTTP_CHECK] {
        for (in_url, user, password, want) in rows {
            let server = always(200, "");
            let to = url(&server, "/").replace("//", &format!("//{in_url}"));
            let mut call = call(op).text("url", to);
            if let Some(user) = user {
                call = call.text("user", user);
            }
            if let Some(password) = password {
                call = call.text("password", password);
            }
            assert_eq!(call.run(&machine).error, None);
            let name = format!("{in_url} {user:?} {password:?}");
            assert_eq!(server.got()[0].header("authorization"), want, "{name}");
        }
    }
}

/// A server cannot say which login the next request has: a `Location` with
/// one is not followed, and the redirection is the answer (network.md,
/// section 4.3).
#[test]
fn a_login_of_a_server_is_never_used() {
    let machine = TestMachine::default();
    for op in [&HTTP_GET as &'static dyn Operation, &NET_DOWNLOAD] {
        for (login, scheme) in [("evil:x@", "http:"), ("evil@", ""), ("@", "http:")] {
            let s = Scratch::new("logins");
            let other = always(200, "one");
            let port = other.port;
            let first = Server::new(None, move |got| {
                let port = match got.header("host").unwrap().rsplit_once(':') {
                    Some((_, own)) if got.line.contains("/in") => own.to_owned(),
                    _ => port.to_string(),
                };
                let to = format!("{scheme}//{login}127.0.0.1:{port}/next");
                answer(302, &[("Location", &to)], b"")
            });
            for path in ["/in", "/out"] {
                let mut call = call(op)
                    .text("url", url(&first, path))
                    .text("user", "me")
                    .text("password", "pass");
                if op.info().name == "net.download" {
                    call = call.text("to", s.path("file"));
                }
                let name = format!("{} {scheme}//{login} {path}", op.info().name);
                let code = call.run(&machine).code();
                assert_eq!(code, Some(Code::UNACCEPTED_STATUS), "{name}");
            }
            let lines = lines(&first);
            assert_eq!(lines, ["GET /in HTTP/1.1", "GET /out HTTP/1.1"]);
            assert_eq!(other.got(), []);
        }
    }
}

/// A secret goes to the first server in the login and the query of the URL
/// and in headers. A redirection takes none of them, and no cookie of the
/// first server, to another one (network.md, sections 4.3 and 9.4).
#[test]
fn nothing_secret_goes_to_another_server() {
    let machine = TestMachine::default();
    for op in [&HTTP_GET as &'static dyn Operation, &NET_DOWNLOAD] {
        // The parts of `headers` that are not public, or none for all of
        // them, and the header `Accept` that the other server gets.
        for (parts, accept) in [
            (&["PRIVATE-TOKEN", "x-api-key"][..], "text/plain"),
            (&[], "*/*"),
        ] {
            let name = format!("{} {parts:?}", op.info().name);
            let s = Scratch::new("secrets");
            let other = always(200, "one");
            let to = url(&other, "/stored");
            let first = Server::new(None, move |got| {
                let to = if got.line.contains("/in") {
                    "/home"
                } else {
                    &to
                };
                let headers = [("Location", to), ("Set-Cookie", "session=secret")];
                answer(302, &headers, b"")
            });
            let headers = [
                ("PRIVATE-TOKEN", "secret-1"),
                ("Accept", "text/plain"),
                ("x-api-key", "secret-2"),
            ]
            .map(|(name, value)| (Value::str(name), Value::str(value)));
            let start = url(&first, "/in?key=secret").replace("//", "//me:secret@");
            let mut call = call(op)
                .value("url", Value::str(&start), Level::Sensitive)
                .value(
                    "headers",
                    Value::map(headers.into()).unwrap(),
                    Level::Sensitive,
                )
                .parts(parts);
            if op.info().name == "net.download" {
                call = call.text("to", s.path("file"));
            }
            assert_eq!(call.run(&machine).error, None, "{name}");

            let got = first.got();
            assert_eq!(got.len(), 2, "{name}");
            for request in got {
                assert_eq!(request.header("private-token"), Some("secret-1"), "{name}");
                assert_eq!(request.header("x-api-key"), Some("secret-2"), "{name}");
                assert_eq!(request.header("accept"), Some("text/plain"), "{name}");
                assert_eq!(request.header("cookie"), None, "{name}");
            }
            let got = other.got();
            assert_eq!(got.len(), 1, "{name}");
            assert_eq!(got[0].line, "GET /stored HTTP/1.1", "{name}");
            assert_eq!(got[0].header("accept"), Some(accept), "{name}");
            for own in [
                "private-token",
                "x-api-key",
                "cookie",
                "authorization",
                "referer",
            ] {
                assert_eq!(got[0].header(own), None, "{name}");
            }
            assert!(!got[0].headers.concat().contains("secret"), "{name}");
        }
    }
}

/// The address of a redirection comes from a header of an answer. A message
/// does not name it if the result, or the first URL, is not public.
#[test]
fn a_message_names_another_server_only_if_it_is_public() {
    let machine = TestMachine::default();
    let nobody = closed_port();
    let closed = format!("http://localhost:{}/", nobody.port);
    let to = closed.clone();
    let first = Server::new(None, move |_| answer(302, &[("Location", &to)], b""));
    let first = url(&first, "/");
    // The URL, its level, the sensitive fields, and whether the message
    // names the server that was not reached.
    let rows: [(&str, Level, &[&str], bool); 5] = [
        (&first, Level::Public, &[], true),
        (&first, Level::Public, &["output"], false),
        (&first, Level::Sensitive, &[], false),
        // The author wrote this address.
        (&closed, Level::Public, &["output"], true),
        (&closed, Level::Sensitive, &[], false),
    ];
    for op in [&HTTP_GET as &'static dyn Operation, &NET_DOWNLOAD] {
        for (url, level, sensitive, named) in rows {
            let s = Scratch::new("names");
            let mut call = call(op)
                .value("url", Value::str(url), level)
                .sensitive(sensitive);
            if op.info().name == "net.download" {
                call = call.text("to", s.path("file"));
            }
            let (code, _, message) = call.run(&machine).error.unwrap();
            assert_eq!(code, Code::SERVER_UNREACHABLE);
            assert_eq!(message.contains("localhost"), named, "{url}: {message}");
        }
    }
}

/// `net.check` opens a connection and sends nothing. It is a check in a dry
/// run as well.
#[test]
fn a_port_that_accepts_a_connection_passes_the_check() {
    let machine = TestMachine::default();
    let (seen, sent) = std::sync::mpsc::channel();
    let open = listen(move |mut stream| {
        let mut all = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stream, &mut all);
        let _ = seen.send(all);
    });
    let check = |host: &str, port: u16| {
        call(&NET_CHECK)
            .text("host", host)
            .arg("port", &port.to_string())
    };
    for host in ["127.0.0.1", "localhost"] {
        for dry in [false, true] {
            let call = check(host, open);
            let ran = if dry {
                call.dry_run(&machine)
            } else {
                call.run(&machine)
            };
            assert_eq!(ran.error, None, "{host} {dry}");
            assert_eq!(ran.fields("outcome changed"), "\"completed\" false");
            let got = sent.recv_timeout(Duration::from_secs(20)).unwrap();
            assert_eq!(got, b"", "{host} {dry}");
        }
    }

    let nobody = closed_port();
    let place = format!("127.0.0.1:{} was not reached: ", nobody.port);
    for (host, port, message) in [
        ("127.0.0.1", nobody.port, place.as_str()),
        ("name.invalid", 1, "name.invalid:1 was not reached: "),
        // No address has this many groups.
        ("1:2:3:4:5:6:7:8:9", 1, "[1:2:3:4:5:6:7:8:9]:1 was not"),
    ] {
        let ran = check(host, port).attempts(2).run(&machine);
        assert_eq!(ran.code(), Some(Code::SERVER_UNREACHABLE), "{host}");
        assert_eq!(
            ran.fields("outcome changed attempts"),
            "\"notStarted\" false 2",
            "{host}"
        );
        let (_, line, said) = ran.error.unwrap();
        assert_eq!(line, 1, "{host}");
        assert!(said.starts_with(message), "{host}: {said}");

        let ran = check(host, port).private().run(&machine);
        let (_, _, said) = ran.error.unwrap();
        assert!(!said.contains(host), "{said}");
        assert!(said.contains(" was not reached: "), "{said}");
    }
}

#[test]
fn an_argument_outside_its_limits_starts_nothing() {
    let machine = TestMachine::default();
    // The operation, its arguments, and the line of the error.
    type Row = (
        &'static dyn Operation,
        Vec<(&'static str, &'static str)>,
        u32,
    );
    const COLON: &str = "\"http://secret%3Ab:c@127.0.0.1:1/\"";
    let good = ("url", "\"http://127.0.0.1:1/\"");
    let rows: Vec<Row> = vec![
        (&HTTP_GET, vec![("url", "\"file:///etc/secret\"")], 2),
        (&HTTP_POST, vec![("url", "\"http://secret:x/\"")], 2),
        (&HTTP_CHECK, vec![("url", "\"secret\"")], 2),
        // A colon in the user name of a URL, also if `user` replaces it.
        (&HTTP_GET, vec![("url", COLON)], 2),
        (&HTTP_POST, vec![("url", COLON), ("user", "\"me\"")], 2),
        (&HTTP_PUT, vec![("url", COLON)], 2),
        (&HTTP_PATCH, vec![("url", COLON)], 2),
        (&HTTP_DELETE, vec![("url", COLON)], 2),
        (&HTTP_CHECK, vec![("url", COLON)], 2),
        (&NET_DOWNLOAD, vec![("url", COLON), ("to", "\"/x\"")], 2),
        (&NET_UPLOAD, vec![("path", "\"/x\""), ("to", COLON)], 3),
        (&NET_CHECK, vec![("host", "\"\""), ("port", "1")], 2),
        (&NET_CHECK, vec![("host", "\"a\""), ("port", "0")], 3),
        (&NET_CHECK, vec![("host", "\"a\""), ("port", "65536")], 3),
        (
            &HTTP_GET,
            vec![good, ("headers", "{\"$map\":{\"A B\":\"secret\"}}")],
            3,
        ),
        (
            &HTTP_GET,
            vec![good, ("headers", "{\"$map\":{\"\":\"secret\"}}")],
            3,
        ),
        (
            &HTTP_GET,
            vec![good, ("headers", "{\"$map\":{\"A\":\"secret\\r\\nB: c\"}}")],
            3,
        ),
        (
            &HTTP_GET,
            vec![good, ("headers", "{\"$map\":{\"A\":\"secret\\u0000\"}}")],
            3,
        ),
        (&HTTP_GET, vec![good, ("user", "\"a:b\"")], 3),
        (&HTTP_GET, vec![good, ("expect", "99")], 3),
        (&HTTP_GET, vec![good, ("expect", "600")], 3),
        (&HTTP_GET, vec![good, ("maxBody", "-1")], 3),
        (&HTTP_GET, vec![good, ("redirects", "-1")], 3),
        (
            &HTTP_GET,
            vec![good, ("connectTimeout", "{\"$duration\":\"0s\"}")],
            3,
        ),
        (&HTTP_PUT, vec![good, ("body", "1")], 3),
        (&NET_DOWNLOAD, vec![good, ("to", "\"\"")], 3),
        (
            &NET_DOWNLOAD,
            vec![good, ("to", "\"/x\""), ("sha256", "\"abc\"")],
            4,
        ),
        (
            &NET_DOWNLOAD,
            vec![good, ("to", "\"/x\""), ("mode", "4096")],
            4,
        ),
        (&NET_UPLOAD, vec![("path", "\"\""), ("to", good.1)], 2),
        (
            &NET_UPLOAD,
            vec![("path", "\"/x\""), ("to", "\"sftp://secret/\"")],
            3,
        ),
        (
            &NET_UPLOAD,
            vec![("path", "\"/x\""), ("to", good.1), ("method", "\"PATCH\"")],
            4,
        ),
    ];
    for (op, args, line) in rows {
        let mut call = call(op).attempts(3);
        for (name, value) in &args {
            call = call.arg(name, value);
        }
        let ran = call.run(&machine);
        let (code, at, message) = ran.error.clone().unwrap();
        let name = format!("{} {args:?}", op.info().name);
        assert_eq!((code, at), (Code::INVALID_ARGUMENT, line), "{name}");
        assert!(!message.contains("secret"), "{name}: {message}");
        assert_eq!(ran.fields("outcome attempts"), "\"notStarted\" 0", "{name}");
    }
}

/// A block of headers that is written in place has public names (secrets.md,
/// section 4), and its values can be secrets (network.md, section 4.2). A
/// map that is not public as a whole, such as one from `json.decode`, has no
/// public part, so the error quotes neither.
#[test]
fn the_error_of_a_header_quotes_its_name_only_if_that_is_public() {
    let machine = TestMachine::default();
    for (level, in_place, named) in [
        (Level::Public, false, true),
        (Level::Sensitive, true, true),
        (Level::Sensitive, false, false),
    ] {
        for (name, value) in [("a name", "hidden"), ("name", "first\nhidden")] {
            let headers = Value::map(vec![(Value::str(name), Value::str(value))]).unwrap();
            let secret = [name];
            let ran = call(&HTTP_GET)
                .text("url", "http://127.0.0.1:1/")
                .value("headers", headers, level)
                .parts(if in_place { &secret } else { &[] })
                .run(&machine);
            let (code, line, message) = ran.error.unwrap();
            assert_eq!((code, line), (Code::INVALID_ARGUMENT, 3));
            assert_eq!(message.contains(&format!("{name:?}")), named, "{message}");
            assert!(!message.contains("hidden"), "{message}");
        }
    }
}

#[test]
fn a_failure_says_how_far_the_request_got_and_decides_about_another_try() {
    let machine = TestMachine::default();
    let closed = closed_port();
    let nobody = format!("http://127.0.0.1:{}/", closed.port);
    let authority = Authority::new();
    let untrusted = Server::new(Some(authority.server("localhost", 2099)), |_| {
        answer(200, &[], b"")
    });
    let tls = format!("https://localhost:{}/", untrusted.port);
    let fields = "outcome changed attempts statusCode";
    let missing = "{\"$missing\":true}";

    for (op, url, code, want) in [
        (&HTTP_GET, &nobody, Code::SERVER_UNREACHABLE, "false 3"),
        (&HTTP_POST, &nobody, Code::SERVER_UNREACHABLE, "false 3"),
        (&HTTP_GET, &tls, Code::SERVER_NOT_TRUSTED, "false 1"),
        (&HTTP_PUT, &tls, Code::SERVER_NOT_TRUSTED, "false 1"),
    ] {
        let ran = call(op).text("url", url).attempts(3).run(&machine);
        assert_eq!(ran.code(), Some(code), "{url}");
        assert_eq!(
            ran.fields(fields),
            format!("\"notStarted\" {want} {missing}"),
            "{url}"
        );
    }
    // `ca` makes the server trusted.
    let ran = call(&HTTP_CHECK)
        .text("url", &tls)
        .text("ca", &authority.pem)
        .run(&machine);
    assert_eq!(ran.error, None);

    // An answer that was cut off: only an operation that is safe to repeat
    // is tried again.
    type Row = (&'static dyn Operation, bool, Option<Code>, &'static str);
    let cut = Some(Code::TRANSFER_INTERRUPTED);
    let rows: [Row; 6] = [
        (&HTTP_GET, false, None, "\"completed\" false 2 200"),
        (&HTTP_PUT, false, None, "\"completed\" null 2 200"),
        (&HTTP_DELETE, false, None, "\"completed\" null 2 200"),
        (
            &HTTP_POST,
            false,
            cut,
            "\"unknown\" null 1 {\"$missing\":true}",
        ),
        (
            &HTTP_PATCH,
            false,
            cut,
            "\"unknown\" null 1 {\"$missing\":true}",
        ),
        (&HTTP_POST, true, None, "\"completed\" false 2 200"),
    ];
    for (op, read_only, code, want) in rows {
        let server = cutting(1);
        let mut call = call(op).text("url", url(&server, "/")).attempts(3);
        if read_only {
            call = call.arg("readOnly", "true");
        }
        let ran = call.run(&machine);
        let name = format!("{} {read_only}", op.info().name);
        assert_eq!(ran.code(), code, "{name}");
        assert_eq!(ran.fields(fields), want, "{name}");
    }

    // A status that is not accepted is tried again as well.
    let server = always(503, "");
    let ran = call(&HTTP_CHECK)
        .text("url", url(&server, "/"))
        .attempts(2)
        .run(&machine);
    assert_eq!(ran.code(), Some(Code::UNACCEPTED_STATUS));
    assert_eq!(server.got().len(), 2);
}

#[test]
fn the_message_of_a_secret_url_names_no_server() {
    let machine = TestMachine::default();
    let s = Scratch::new("secret-url");
    let closed = closed_port();
    let url = format!("http://127.0.0.1:{}/token", closed.port);
    for (level, named) in [(Level::Public, true), (Level::Sensitive, false)] {
        for op in [&HTTP_GET as &'static dyn Operation, &NET_DOWNLOAD] {
            let mut call = call(op).value("url", Value::str(&url), level);
            if op.info().name == "net.download" {
                call = call.text("to", s.path("file"));
            }
            let (_, _, message) = call.run(&machine).error.unwrap();
            assert_eq!(
                message.contains(&closed.port.to_string()),
                named,
                "{message}"
            );
            assert!(!message.contains("token"), "{message}");
        }
    }
}

#[test]
fn a_deadline_ends_a_request_that_gets_no_answer() {
    let machine = TestMachine::default();
    let hang = Duration::from_secs(60);
    let (has, mut requests) = mpsc::channel();
    let port = listen(move |mut stream| {
        let _ = stream.read(&mut [0; 1024]);
        let _ = has.send(());
        std::thread::sleep(3 * hang);
    });
    let s = Scratch::new("deadline");
    let file = s.put("file", "one", 0o644);
    let url = format!("http://127.0.0.1:{port}/");
    for (call, outcome) in [
        (call(&HTTP_GET).text("url", &url), "\"unknown\" false"),
        (call(&HTTP_POST).text("url", &url), "\"unknown\" null"),
        (
            call(&NET_DOWNLOAD).text("url", &url).text("to", &file),
            "\"completed\" false",
        ),
        (
            call(&NET_UPLOAD).text("path", &file).text("to", &url),
            "\"unknown\" null",
        ),
    ] {
        let call = call.attempts(3).policy(Policy::Timeout, Value::duration(1));
        let clock = ManualClock::new(Timestamp::default());
        let (clock, requests) = (&clock, &mut requests);
        let (ran, took) = std::thread::scope(|scope| {
            // The deadline passes when the server has the request.
            let stopper = scope.spawn(move || {
                let _ = requests.recv_timeout(hang);
                clock.advance(1);
                Instant::now()
            });
            let ran = run_at(call.inv, &machine, &Run, clock);
            let ended = Instant::now();
            (
                ran,
                ended.saturating_duration_since(stopper.join().unwrap()),
            )
        });
        assert!(took < hang, "{took:?}");
        assert_eq!(ran.code(), Some(Code::TIMEOUT), "{outcome}");
        assert_eq!(ran.fields("outcome changed"), outcome);
    }
    assert_eq!(s.names(), ["file"]);
}

#[test]
fn a_download_makes_the_file_have_the_content() {
    let machine = TestMachine::default();
    let s = Scratch::new("download");
    let server = always(200, "one");
    let link = s.path("link");
    symlink("same", &link).unwrap();
    s.put("same", "one", 0o640);
    s.put("other", "two", 0o600);
    // The file, `sha256`, `mode`, `changed`, the mode of the file after it,
    // and how many requests it takes.
    type Row = (
        &'static str,
        Option<String>,
        Option<&'static str>,
        bool,
        u32,
        usize,
    );
    let rows: [Row; 9] = [
        ("new", None, None, true, 0o644, 1),
        ("private", None, Some("384"), true, 0o600, 1),
        ("other", None, None, true, 0o600, 1),
        ("same", None, None, false, 0o640, 1),
        ("same", None, Some("416"), false, 0o640, 1),
        ("link", None, Some("384"), true, 0o600, 1),
        ("same", Some(ONE.to_owned()), None, false, 0o600, 0),
        (
            "link",
            Some(ONE.to_uppercase()),
            Some("416"),
            true,
            0o640,
            0,
        ),
        ("checked", Some(ONE.to_owned()), None, true, 0o644, 1),
    ];
    for (name, sha256, mode_of, changed, bits, requests) in rows {
        let before = server.got().len();
        let path = s.path(name);
        let mut call = call(&NET_DOWNLOAD)
            .text("url", url(&server, "/file"))
            .text("to", &path);
        if let Some(sha256) = &sha256 {
            call = call.text("sha256", sha256);
        }
        if let Some(mode) = mode_of {
            call = call.arg("mode", mode);
        }
        let ran = call.run(&machine);
        let name = format!("{name} {sha256:?} {mode_of:?}");
        assert_eq!(ran.error, None, "{name}");
        assert_eq!(
            ran.fields("outcome changed"),
            format!("\"completed\" {changed}"),
            "{name}"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "one", "{name}");
        assert_eq!(mode(&path), bits, "{name}");
        assert_eq!(server.got().len() - before, requests, "{name}");
    }
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(
        s.names(),
        ["checked", "link", "new", "other", "private", "same"]
    );
}

#[test]
fn a_download_that_fails_leaves_the_target() {
    let machine = TestMachine::default();
    let s = Scratch::new("failed-download");
    let old = s.put("old", "old", 0o600);
    let directory = s.path("directory");
    fs::create_dir(&directory).unwrap();
    let wrong = "0".repeat(64);
    // The server, the file, `sha256`, the code, the outcome, the tries, and
    // how many requests they make.
    type Row<'a> = (Server, String, Option<&'a str>, Code, &'a str, u32, usize);
    let rows: [Row<'_>; 7] = [
        (
            always(200, "one"),
            old.clone(),
            Some(&wrong),
            Code::DIGEST_MISMATCH,
            "completed",
            1,
            1,
        ),
        (
            always(200, "one"),
            s.path("new"),
            Some(&wrong),
            Code::DIGEST_MISMATCH,
            "completed",
            1,
            1,
        ),
        (
            cutting(9),
            old.clone(),
            None,
            Code::TRANSFER_INTERRUPTED,
            "completed",
            2,
            2,
        ),
        (
            always(404, "no"),
            old.clone(),
            None,
            Code::UNACCEPTED_STATUS,
            "completed",
            2,
            2,
        ),
        (
            always(200, "one"),
            directory.clone(),
            None,
            Code::WRONG_FILE_KIND,
            "completed",
            2,
            0,
        ),
        (
            always(200, "one"),
            directory,
            Some(ONE),
            Code::WRONG_FILE_KIND,
            "completed",
            2,
            0,
        ),
        (
            always(200, "one"),
            s.path("no/new"),
            None,
            Code::FILE_NOT_FOUND,
            "completed",
            2,
            0,
        ),
    ];
    for (server, to, sha256, code, outcome, tries, requests) in rows {
        let mut call = call(&NET_DOWNLOAD)
            .text("url", url(&server, "/"))
            .text("to", &to)
            .attempts(2);
        if let Some(sha256) = sha256 {
            call = call.text("sha256", sha256);
        }
        let ran = call.run(&machine);
        assert_eq!(ran.code(), Some(code), "{to}");
        assert_eq!(
            ran.fields("outcome changed attempts"),
            format!("\"{outcome}\" false {tries}"),
            "{to} {code}"
        );
        assert_eq!(server.got().len(), requests, "{to} {code}");
        assert_eq!(s.names(), ["directory", "old"], "{to} {code}");
        assert_eq!(fs::read_to_string(&old).unwrap(), "old");
    }
    let closed = closed_port();
    let ran = call(&NET_DOWNLOAD)
        .text("url", format!("http://127.0.0.1:{}/", closed.port))
        .text("to", &old)
        .run(&machine);
    assert_eq!(ran.code(), Some(Code::SERVER_UNREACHABLE));
    assert_eq!(ran.fields("outcome changed"), "\"notStarted\" false");

    // The next try fetches the whole content.
    let server = cutting(1);
    let ran = call(&NET_DOWNLOAD)
        .text("url", url(&server, "/"))
        .text("to", &old)
        .attempts(2)
        .run(&machine);
    assert_eq!(ran.error, None);
    assert_eq!(ran.fields("changed attempts"), "true 2");
    assert_eq!(fs::read_to_string(&old).unwrap(), "one");
    assert_eq!(s.names(), ["directory", "old"]);
}

#[test]
fn a_dry_run_of_a_download_compares_the_target() {
    let machine = TestMachine::default();
    let s = Scratch::new("dry-download");
    let server = always(200, "one");
    s.put("file", "one", 0o640);
    s.put("empty", "", 0o640);
    let other = "0".repeat(64);
    let unknown = "{\"$unknown\":true}";
    let planned = Some(StepState::Planned);
    // The file, `sha256`, `mode`, `changed` and the state.
    type Row<'a> = (
        &'a str,
        Option<&'a str>,
        Option<&'a str>,
        &'a str,
        Option<StepState>,
    );
    let rows: [Row<'_>; 7] = [
        ("none", None, None, "true", planned),
        ("none", Some(ONE), None, "true", planned),
        ("file", Some(ONE), None, "false", None),
        ("file", Some(ONE), Some("416"), "false", None),
        ("file", Some(ONE), Some("384"), "true", planned),
        ("file", Some(&other), None, "true", planned),
        ("empty", None, None, unknown, planned),
    ];
    for (name, sha256, mode_of, changed, state) in rows {
        let mut call = call(&NET_DOWNLOAD)
            .text("url", url(&server, "/"))
            .text("to", s.path(name));
        if let Some(sha256) = sha256 {
            call = call.text("sha256", sha256);
        }
        if let Some(mode) = mode_of {
            call = call.arg("mode", mode);
        }
        let ran = call.dry_run(&machine);
        let name = format!("{name} {sha256:?} {mode_of:?}");
        assert_eq!(ran.error, None, "{name}");
        assert_eq!(ran.fields("changed"), changed, "{name}");
        assert_eq!(ran.state, state, "{name}");
    }
    // The rules for the target are those of a run.
    for (path, code) in [
        (s.path(""), Code::WRONG_FILE_KIND),
        (s.path("no/file"), Code::FILE_NOT_FOUND),
    ] {
        let ran = call(&NET_DOWNLOAD)
            .text("url", url(&server, "/"))
            .text("to", path)
            .dry_run(&machine);
        assert_eq!(ran.code(), Some(code));
    }
    assert_eq!(lines(&server), [""; 0]);
    assert_eq!(s.names(), ["empty", "file"]);
    assert_eq!(mode(&s.path("file")), 0o640);
}

#[test]
fn a_dry_run_sends_only_what_reads() {
    let machine = TestMachine::default();
    let s = Scratch::new("dry-requests");
    let file = s.put("file", "one", 0o644);
    let server = always(200, "one");
    let to = url(&server, "/");
    let planned = Some(StepState::Planned);
    for (i, (call, line, changed, state)) in [
        (call(&HTTP_GET).text("url", &to), Some("GET"), "false", None),
        (
            call(&HTTP_CHECK).text("url", &to),
            Some("GET"),
            "false",
            None,
        ),
        (
            call(&HTTP_POST).text("url", &to).arg("readOnly", "true"),
            Some("POST"),
            "false",
            None,
        ),
        (call(&HTTP_POST).text("url", &to), None, "null", planned),
        (call(&HTTP_DELETE).text("url", &to), None, "null", planned),
        (
            call(&NET_UPLOAD).text("path", &file).text("to", &to),
            None,
            "null",
            planned,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let before = server.got().len();
        let ran = call.dry_run(&machine);
        assert_eq!(ran.error, None, "row {i}");
        assert_eq!(ran.fields("changed"), changed, "row {i}");
        assert_eq!(ran.state, state, "row {i}");
        let sent: Vec<String> = lines(&server).split_off(before);
        let want: Vec<String> = line.iter().map(|m| format!("{m} / HTTP/1.1")).collect();
        assert_eq!(sent, want, "row {i}");
    }
}

#[test]
fn an_upload_sends_the_file_with_its_length() {
    let machine = TestMachine::default();
    let s = Scratch::new("upload");
    let file = s.put("db 1.sql", "content", 0o600);
    let empty = s.put("empty", "", 0o600);
    let link = s.path("link");
    symlink("db 1.sql", &link).unwrap();
    let server = always(201, "stored");
    // The file, the path of the URL, `method`, and what the server got.
    type Row<'a> = (&'a str, &'a str, Option<&'a str>, &'a str, &'a str);
    let rows: [Row<'_>; 5] = [
        (&file, "/in/", None, "PUT /in/db%201.sql", "content"),
        (&file, "/in", None, "PUT /in", "content"),
        (
            &file,
            "/in/?k=v",
            Some("POST"),
            "POST /in/db%201.sql?k=v",
            "content",
        ),
        (&link, "/", Some("PUT"), "PUT /link", "content"),
        (&empty, "/x", None, "PUT /x", ""),
    ];
    for (i, (path, to, method, line, content)) in rows.into_iter().enumerate() {
        let mut call = call(&NET_UPLOAD)
            .text("path", path)
            .text("to", url(&server, to));
        if let Some(method) = method {
            call = call.text("method", method);
        }
        let ran = call.run(&machine);
        assert_eq!(ran.error, None, "{line}");
        assert_eq!(
            ran.fields("outcome changed statusCode"),
            "\"completed\" null 201"
        );
        let got = &server.got()[i];
        assert_eq!(got.line, format!("{line} HTTP/1.1"));
        assert_eq!(got.body, content.as_bytes(), "{line}");
        let length = content.len().to_string();
        assert_eq!(got.header("content-length"), Some(length.as_str()));
    }

    // A file that cannot be sent makes no request.
    let before = server.got().len();
    for (path, code) in [
        (s.path("none"), Code::FILE_NOT_FOUND),
        (s.path(""), Code::WRONG_FILE_KIND),
    ] {
        let ran = call(&NET_UPLOAD)
            .text("path", path)
            .text("to", url(&server, "/"))
            .run(&machine);
        assert_eq!(ran.code(), Some(code));
        assert_eq!(ran.fields("outcome changed"), "\"notStarted\" false");
    }
    assert_eq!(server.got().len(), before);

    // The status is judged, and an upload is not repeated when nobody can
    // say what the server kept.
    let ran = call(&NET_UPLOAD)
        .text("path", &file)
        .text("to", url(&server, "/"))
        .arg("expect", "200")
        .run(&machine);
    assert_eq!(ran.code(), Some(Code::UNACCEPTED_STATUS));
    assert_eq!(ran.fields("statusCode"), "201");
    let port = listen(|mut stream| {
        let _ = stream.read(&mut [0; 1024]);
        let _ = stream.write_all(b"HTTP/1.1 ");
    });
    let ran = call(&NET_UPLOAD)
        .text("path", &file)
        .text("to", format!("http://127.0.0.1:{port}/"))
        .attempts(3)
        .run(&machine);
    assert_eq!(ran.code(), Some(Code::TRANSFER_INTERRUPTED));
    assert_eq!(ran.fields("outcome attempts"), "\"unknown\" 1");
}

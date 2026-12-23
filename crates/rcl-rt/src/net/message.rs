//! The messages of HTTP/1.1: the head and the body of a request, the head
//! of an answer, and the reader of its body.

use std::io::{self, BufRead, BufReader, Read, Write};

use data_encoding::BASE64;

use super::url::Url;
use super::{Content, Request, Wire};
use crate::clock::Watch;
use crate::diag::Code;
use crate::host::{Connection, Failure, Progress};
use crate::message::Message;
use crate::say;

/// The most bytes and headers of the head of an answer.
const HEAD_MAX: usize = 64 * 1024;
const HEADERS_MAX: usize = 100;
/// The pieces in which a body moves.
const PIECE: usize = 64 * 1024;
/// The most bytes of the line that starts a chunk, and of all the lines
/// after the last one.
const LINE_MAX: u64 = 8 * 1024;

/// The answer of a server.
pub struct Answer<'a> {
    /// The status, at least 200.
    pub status: u16,
    /// The headers in their order. The names are in lower case.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Body<'a>,
}

/// The body of an answer. Every error of its [`Read`] is made from a
/// [`Failure`].
pub struct Body<'a> {
    from: BufReader<Box<dyn Connection + 'a>>,
    left: Left,
}

/// What is left of a body.
enum Left {
    /// This many bytes.
    Bytes(u64),
    /// This many bytes of a chunk, and then the next chunk.
    Chunk(u64),
    /// Everything until the connection ends.
    All,
}

/// An `Authorization` value for Basic authentication.
pub fn basic(user: &str, password: &str) -> String {
    format!(
        "Basic {}",
        BASE64.encode(format!("{user}:{password}").as_bytes())
    )
}

/// Sends a request and reads the head of its answer. `proxy` is a proxy
/// that gets the request in the place of the server.
pub(super) fn exchange<'a>(
    connection: Box<dyn Connection + 'a>,
    request: Request<'_, '_>,
    proxy: Option<&Url>,
    watch: &Watch<'_>,
) -> Result<Answer<'a>, Failure> {
    let mut connection = connection;
    let mut source = None;
    let sent = write_request(&mut *connection, request, proxy, watch, &mut source);
    if let Some(failure) = source {
        return Err(failure);
    }
    if let Err(e) = sent {
        let failure = interrupted(e);
        if failure.code != Code::TRANSFER_INTERRUPTED {
            return Err(failure);
        }
        // A server can answer and close before it has read the whole body.
        return answer(connection).map_err(|_| failure);
    }
    answer(connection).map_err(interrupted)
}

/// The failure of a request that has no whole answer after it started.
fn interrupted(e: io::Error) -> Failure {
    Failure::from_io(e).unwrap_or_else(|e| {
        let why = match e.kind() {
            io::ErrorKind::UnexpectedEof => {
                "the connection ended before the answer was complete".into()
            }
            io::ErrorKind::InvalidData => say!("the server gave no usable answer: {}", e),
            _ => say!(
                "the connection failed before the answer was complete: {}",
                e
            ),
        };
        Failure::new(Code::TRANSFER_INTERRUPTED, Progress::Unknown, why)
    })
}

/// Writes the request. A failure of the source of the body goes to
/// `source`.
fn write_request(
    to: &mut dyn Connection,
    request: Request<'_, '_>,
    proxy: Option<&Url>,
    watch: &Watch<'_>,
    source: &mut Option<Failure>,
) -> io::Result<()> {
    let url = request.url;
    let given = |name: &str| {
        request
            .headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    let mut head = format!("{} ", request.method);
    if proxy.is_some() {
        head.push_str("http://");
        head.push_str(&url.authority());
    }
    head.push_str(&url.target);
    head.push_str(" HTTP/1.1\r\n");
    let mut header = |name: &str, value: &str| {
        if given(name).is_none() {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
    };
    header("Host", &url.authority());
    header("User-Agent", "runcil");
    header("Accept", "*/*");
    header("Accept-Encoding", "identity");
    header("Connection", "close");
    if let Some((user, password)) = proxy.and_then(|p| p.login.as_ref()) {
        header("Proxy-Authorization", &basic(user, password));
    }
    // A Content-Length or a Transfer-Encoding of the caller says how the
    // body is sent (network.md, section 5).
    let framed = given("Content-Length").is_some() || given("Transfer-Encoding").is_some();
    match &request.body {
        _ if framed => {}
        Content::None => {}
        Content::Bytes(bytes) => header("Content-Length", &bytes.len().to_string()),
        Content::Sized(size, _) => header("Content-Length", &size.to_string()),
        Content::Stream(_) => header("Transfer-Encoding", "chunked"),
    }
    for (name, value) in request.headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let chunked = match given("Transfer-Encoding") {
        Some(coding) => ends_chunked(coding),
        None => !framed && matches!(request.body, Content::Stream(_)),
    };
    to.write_all(head.as_bytes())?;
    let mut bytes: &[u8] = &[];
    let mut part;
    // How many bytes a body with a known size still has.
    let mut left = None;
    let body: &mut dyn Read = match request.body {
        Content::None => &mut bytes,
        Content::Bytes(b) => {
            bytes = b;
            &mut bytes
        }
        Content::Stream(reader) => reader,
        // A file that grew meanwhile gives the bytes that its length says.
        Content::Sized(size, reader) => {
            left = Some(size);
            part = reader.take(size);
            &mut part
        }
    };
    let mut piece = vec![0; PIECE];
    loop {
        let read = match body.read(&mut piece) {
            Ok(0) if left.is_some_and(|left| left > 0) => Err(io::Error::other(Message::from(
                "it is shorter than it was at the start",
            ))),
            read => read,
        };
        let n = match read {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                *source = super::stopped(watch);
                if source.is_some() {
                    return Ok(());
                }
                continue;
            }
            Err(e) => {
                let failure = Failure::from_io(e).unwrap_or_else(|e| {
                    Failure::new(
                        Code::FILE_ERROR,
                        Progress::Unknown,
                        say!("the body of the request cannot be read: {}", e),
                    )
                });
                // The server got a part of the request.
                *source = Some(Failure {
                    progress: Progress::Unknown,
                    ..failure
                });
                return Ok(());
            }
        };
        if let Some(left) = &mut left {
            *left -= n as u64;
        }
        if chunked {
            to.write_all(format!("{n:x}\r\n").as_bytes())?;
        }
        to.write_all(&piece[..n])?;
        if chunked {
            to.write_all(b"\r\n")?;
        }
        if n == 0 {
            return to.flush();
        }
    }
}

/// Whether the last of the codings of a `Transfer-Encoding` is `chunked`.
fn ends_chunked(codings: &str) -> bool {
    codings
        .rsplit(',')
        .next()
        .is_some_and(|c| c.trim().eq_ignore_ascii_case("chunked"))
}

/// Asks a proxy for a tunnel. Gives the connection and the status of the
/// answer.
pub(super) fn tunnel<'a>(
    mut wire: Wire<'a>,
    proxy: &Url,
    url: &Url,
) -> io::Result<(Wire<'a>, u16)> {
    let place = url.place();
    let mut head = format!("CONNECT {place} HTTP/1.1\r\nHost: {place}\r\nUser-Agent: runcil\r\n");
    if let Some((user, password)) = &proxy.login {
        head.push_str(&format!(
            "Proxy-Authorization: {}\r\n",
            basic(user, password)
        ));
    }
    head.push_str("\r\n");
    wire.write_all(head.as_bytes())?;
    // The server speaks only after the client does, so nothing follows the
    // head that the buffer could keep from the connection.
    let mut from = BufReader::new(wire);
    let (status, _) = read_head(&mut from)?;
    Ok((from.into_inner(), status))
}

/// Reads the head of the answer and says how its body ends.
fn answer(connection: Box<dyn Connection + '_>) -> io::Result<Answer<'_>> {
    let mut from = BufReader::with_capacity(PIECE, connection);
    let (status, headers) = read_head(&mut from)?;
    let values = |name: &'static str| {
        headers
            .iter()
            .filter(move |(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };
    let mut codings = values("transfer-encoding").peekable();
    let left = if status == 204 || status == 304 {
        Left::Bytes(0)
    } else if codings.peek().is_some() {
        // The client asks for no other coding.
        if codings.any(|c| !c.trim().eq_ignore_ascii_case("chunked")) {
            return Err(malformed("the coding of its body is not known"));
        }
        Left::Chunk(0)
    } else {
        let mut length = None;
        for text in values("content-length").flat_map(|v| v.split(',')) {
            let n = number(text.trim(), 10).ok_or_else(|| malformed("its length is no number"))?;
            if length.is_some_and(|l| l != n) {
                return Err(malformed("it has two lengths"));
            }
            length = Some(n);
        }
        length.map_or(Left::All, Left::Bytes)
    };
    let body = Body { from, left };
    Ok(Answer {
        status,
        headers,
        body,
    })
}

fn malformed(why: impl Into<Message>) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        say!("the answer is not HTTP/1.1: {}", why.into()),
    )
}

/// A number without a sign.
fn number(text: &str, radix: u32) -> Option<u64> {
    if !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(text, radix).ok()
}

/// The status and the headers of an answer.
type Head = (u16, Vec<(String, String)>);

/// Reads heads until one has a status of at least 200.
fn read_head(from: &mut impl BufRead) -> io::Result<Head> {
    let mut size = 0;
    loop {
        let mut head = Vec::new();
        let (status, headers) = loop {
            let before = head.len();
            let piece = from.fill_buf()?;
            if piece.is_empty() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let took = piece.len();
            head.extend_from_slice(piece);
            if let Some((end, parsed)) = parse(&head)? {
                from.consume(end - before);
                size += end;
                break parsed;
            }
            from.consume(took);
            if size + head.len() >= HEAD_MAX {
                return Err(malformed("its head is larger than 64 KiB"));
            }
        };
        if size > HEAD_MAX {
            return Err(malformed("its head is larger than 64 KiB"));
        }
        if status >= 200 {
            return Ok((status, headers));
        }
    }
}

/// Parses a head. `None` if it is not complete.
fn parse(bytes: &[u8]) -> io::Result<Option<(usize, Head)>> {
    let mut headers = [httparse::EMPTY_HEADER; HEADERS_MAX];
    let mut answer = httparse::Response::new(&mut headers);
    match answer.parse(bytes) {
        Ok(httparse::Status::Partial) => Ok(None),
        Ok(httparse::Status::Complete(end)) => {
            let status = answer.code.unwrap_or_default();
            let headers = answer
                .headers
                .iter()
                .map(|h| {
                    (
                        h.name.to_ascii_lowercase(),
                        String::from_utf8_lossy(h.value).into_owned(),
                    )
                })
                .collect();
            Ok(Some((end, (status, headers))))
        }
        Err(e) => Err(malformed(e.to_string())),
    }
}

impl Body<'_> {
    /// Reads the line that starts the next chunk, and after the last chunk
    /// the lines to the end of the answer.
    fn next_chunk(&mut self) -> io::Result<u64> {
        let mut limit = LINE_MAX;
        let size = self.line(&mut limit)?;
        let size = size.split(|b| *b == b';').next().unwrap_or_default();
        let size = std::str::from_utf8(size)
            .ok()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| number(s, 16))
            .ok_or_else(|| malformed("a chunk has no size"))?;
        if size == 0 {
            while !self.line(&mut limit)?.is_empty() {}
        }
        Ok(size)
    }

    /// Reads a line without its end, and takes its length from `limit`.
    fn line(&mut self, limit: &mut u64) -> io::Result<Vec<u8>> {
        let mut line = Vec::new();
        let n = (&mut self.from).take(*limit).read_until(b'\n', &mut line)?;
        *limit -= n as u64;
        if line.pop() != Some(b'\n') {
            return Err(if *limit == 0 {
                malformed("a line between its chunks is too long")
            } else {
                io::ErrorKind::UnexpectedEof.into()
            });
        }
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Ok(line)
    }

    fn step(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = match &mut self.left {
            Left::All => return self.from.read(buf),
            Left::Bytes(0) => return Ok(0),
            Left::Bytes(n) => n,
            Left::Chunk(0) => {
                let size = self.next_chunk()?;
                if size == 0 {
                    self.left = Left::Bytes(0);
                    return Ok(0);
                }
                self.left = Left::Chunk(size);
                return self.step(buf);
            }
            Left::Chunk(n) => n,
        };
        let most = usize::try_from(*left).unwrap_or(usize::MAX).min(buf.len());
        let n = self.from.read(&mut buf[..most])?;
        if n == 0 && most > 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        *left -= n as u64;
        if let Left::Chunk(0) = self.left {
            let mut end = [0; 2];
            self.from.read_exact(&mut end)?;
            if end != *b"\r\n" {
                return Err(malformed("a chunk is longer than its size"));
            }
        }
        Ok(n)
    }
}

impl Read for Body<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.step(buf).map_err(|e| {
            if e.kind() == io::ErrorKind::Interrupted {
                return e;
            }
            interrupted(e).into()
        })
    }
}

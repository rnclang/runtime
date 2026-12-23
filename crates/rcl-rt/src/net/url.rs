//! The URLs of network operations (network.md, section 4.1): `http` and
//! `https`, split into what the client needs.
//!
//! No message of this module holds a part of a URL, because a URL can be a
//! secret.

use std::fmt::Write as _;
use std::net::IpAddr;

/// A URL of a server or of a proxy.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Url {
    /// Whether the scheme is `https`.
    pub secure: bool,
    /// The host in lower case, an IPv6 address without its brackets.
    pub host: String,
    /// The port, the one of the scheme if the URL names none.
    pub port: u16,
    /// The user name and the password, decoded.
    pub login: Option<(String, String)>,
    /// The path and the query as a request sends them. It starts with `/`.
    pub target: String,
}

impl Url {
    /// Reads a URL. An error says what is wrong, for the message of
    /// `RCL4005`.
    pub fn parse(text: &str) -> Result<Url, &'static str> {
        let (scheme, rest) = text
            .split_once("://")
            .ok_or("it does not start with http:// or https://")?;
        let secure = if scheme.eq_ignore_ascii_case("https") {
            true
        } else if scheme.eq_ignore_ascii_case("http") {
            false
        } else {
            return Err("its scheme is not http or https");
        };
        if text.chars().any(char::is_control) {
            return Err("it has a control character");
        }
        let rest = rest.split('#').next().unwrap_or_default();
        let (authority, target) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let (login, place) = match authority.rsplit_once('@') {
            Some((login, place)) => (Some(login), place),
            None => (None, authority),
        };
        let login = match login {
            None => None,
            Some(login) => {
                let (user, password) = login.split_once(':').unwrap_or((login, ""));
                Some((decode(user)?, decode(password)?))
            }
        };
        let (host, port) = split_port(place).ok_or("its port is not a number up to 65535")?;
        let host = match host.strip_prefix('[') {
            Some(address) => address
                .strip_suffix(']')
                .filter(|a| a.parse::<std::net::Ipv6Addr>().is_ok())
                .ok_or("its host is not an address")?,
            None => host,
        };
        let name = |c: char| c.is_ascii_alphanumeric() || "-._~:".contains(c);
        if host.is_empty() || !host.chars().all(name) {
            return Err("it has no host, or one with a character that a name cannot have");
        }
        let mut path = encode(target);
        if !path.starts_with('/') {
            path.insert(0, '/');
        }
        Ok(Url {
            secure,
            host: host.to_ascii_lowercase(),
            port: port.unwrap_or(if secure { 443 } else { 80 }),
            login,
            target: path,
        })
    }

    /// The URL that `reference`, the header `Location` of an answer to this
    /// URL, names (RFC 3986, section 5). It has no login: that of this URL
    /// does not go over to it, and a reference with one is an error. So is a
    /// reference from `https` to `http` (network.md, section 4.3). An error
    /// says why the reference cannot be followed.
    pub fn join(&self, reference: &str) -> Result<Url, &'static str> {
        let reference = reference.split('#').next().unwrap_or_default();
        let scheme = if self.secure { "https" } else { "http" };
        let absolute = if has_scheme(reference) {
            Some(Url::parse(reference)?)
        } else if reference.starts_with("//") {
            Some(Url::parse(&format!("{scheme}:{reference}"))?)
        } else {
            None
        };
        if let Some(url) = absolute {
            if url.login.is_some() {
                return Err("its address has a user name or a password");
            }
            if self.secure && !url.secure {
                return Err("it goes from https to http");
            }
            return Ok(url);
        }
        if reference.chars().any(char::is_control) {
            return Err("it has a control character");
        }
        let (path, _) = split_query(&self.target);
        let reference = encode(reference);
        let target = match reference.chars().next() {
            None => self.target.clone(),
            Some('?') => format!("{path}{reference}"),
            Some(_) => {
                let (to, query) = split_query(&reference);
                let to = if to.starts_with('/') {
                    without_dots(to)
                } else {
                    let directory = &path[..=path.rfind('/').unwrap_or(0)];
                    without_dots(&format!("{directory}{to}"))
                };
                format!("{to}{query}")
            }
        };
        Ok(Url {
            login: None,
            target,
            ..self.clone()
        })
    }

    /// Whether the host is `localhost` or a loopback address: the machine
    /// that opens the connection.
    pub fn is_loopback(&self) -> bool {
        match self.host.parse::<IpAddr>() {
            Ok(address) => address.is_loopback(),
            Err(_) => self.host.trim_end_matches('.') == "localhost",
        }
    }

    /// Whether both URLs have the scheme, the host and the port of each
    /// other.
    pub fn same_place(&self, other: &Url) -> bool {
        (self.secure, &self.host, self.port) == (other.secure, &other.host, other.port)
    }

    /// Adds `name` to the path if the path ends with `/`.
    pub fn complete(&mut self, name: &str) {
        let (path, _) = split_query(&self.target);
        if path.ends_with('/') {
            let at = path.len();
            self.target.insert_str(at, &encode_segment(name));
        }
    }

    /// The host as a URL writes it: an IPv6 address in brackets.
    pub fn host_text(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }

    /// The host, and the port unless it is the one of the scheme: the
    /// value of the header `Host`.
    pub fn authority(&self) -> String {
        if self.port == if self.secure { 443 } else { 80 } {
            self.host_text()
        } else {
            self.place()
        }
    }

    /// The host and the port, such as `example.com:443`.
    pub fn place(&self) -> String {
        format!("{}:{}", self.host_text(), self.port)
    }
}

/// Whether a reference starts with a scheme.
fn has_scheme(reference: &str) -> bool {
    let Some((scheme, _)) = reference.split_once(':') else {
        return false;
    };
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
}

/// Splits a target into the path and the rest, which starts with `?` or is
/// empty.
fn split_query(target: &str) -> (&str, &str) {
    target.split_at(target.find('?').unwrap_or(target.len()))
}

/// Resolves the segments `.` and `..` of an absolute path (RFC 3986,
/// section 5.2.4).
fn without_dots(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut segments = path.split('/').skip(1).peekable();
    while let Some(segment) = segments.next() {
        let last = segments.peek().is_none();
        match segment {
            "." => {}
            ".." => {
                out.pop();
            }
            _ => {
                out.push(segment);
                continue;
            }
        }
        if last {
            out.push("");
        }
    }
    format!("/{}", out.join("/"))
}

/// Splits `host:port`. The host keeps its brackets, and an empty port is
/// none. `None` for a port that is no number up to 65535.
pub(super) fn split_port(place: &str) -> Option<(&str, Option<u16>)> {
    let colon = match place.rfind(':') {
        Some(colon) if !place[colon..].contains(']') => colon,
        _ => return Some((place, None)),
    };
    let (host, port) = (&place[..colon], &place[colon + 1..]);
    if port.is_empty() {
        return Some((host, None));
    }
    if !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((host, Some(port.parse().ok()?)))
}

/// Encodes the characters that a request cannot carry in its first line:
/// a space, `"`, `<`, `>` and everything outside ASCII, as UTF-8.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_graphic() && !b"\"<>".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Encodes a name as one segment of a path: only the characters that no URL
/// gives a meaning to stay.
fn encode_segment(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Decodes the `%` sequences of a user name or a password.
fn decode(text: &str) -> Result<String, &'static str> {
    const WRONG: &str = "its user name or password has a wrong % sequence";
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            out.push(byte);
            continue;
        }
        let mut digit = || bytes.next().and_then(|b| char::from(b).to_digit(16));
        let (Some(high), Some(low)) = (digit(), digit()) else {
            return Err(WRONG);
        };
        out.push(u8::try_from(high * 16 + low).map_err(|_| WRONG)?);
    }
    String::from_utf8(out).map_err(|_| WRONG)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_split() {
        type Row = (&'static str, bool, &'static str, u16, &'static str);
        let rows: [Row; 9] = [
            ("http://example.com", false, "example.com", 80, "/"),
            (
                "HTTPS://Example.COM/A?b=C#d",
                true,
                "example.com",
                443,
                "/A?b=C",
            ),
            (
                "https://example.com:8443?q",
                true,
                "example.com",
                8443,
                "/?q",
            ),
            ("http://example.com:/x", false, "example.com", 80, "/x"),
            ("http://[2001:DB8::1]:81/", false, "2001:db8::1", 81, "/"),
            ("http://[::1]", false, "::1", 80, "/"),
            ("http://127.0.0.1:1/a//b", false, "127.0.0.1", 1, "/a//b"),
            (
                "http://h/a b/\u{e9}?%41\"",
                false,
                "h",
                80,
                "/a%20b/%C3%A9?%41%22",
            ),
            ("http://h/p:1@x", false, "h", 80, "/p:1@x"),
        ];
        for (text, secure, host, port, target) in rows {
            let url = Url::parse(text).unwrap();
            assert_eq!(
                (url.secure, url.host.as_str(), url.port, url.target.as_str()),
                (secure, host, port, target),
                "{text}"
            );
            assert_eq!(url.login, None, "{text}");
        }
    }

    #[test]
    fn the_login_of_a_url_is_decoded() {
        for (text, user, password) in [
            ("http://me@h/", "me", ""),
            ("http://me:a%3Ab%40@h/", "me", "a:b@"),
            ("http://me:x@y@h/", "me", "x@y"),
        ] {
            let url = Url::parse(text).unwrap();
            assert_eq!(url.host, "h");
            assert_eq!(url.login, Some((user.to_owned(), password.to_owned())));
        }
    }

    #[test]
    fn a_wrong_url_is_refused_and_not_quoted() {
        for text in [
            "",
            "example.com/secret",
            "ftp://secret/",
            "http://",
            "http:///secret",
            "http://secret:99999/",
            "http://secret:+1/",
            "http://sec ret/",
            "http://secr\u{e9}t/",
            "http://[secret]/",
            "http://[::1/secret",
            "http://h/secret\r\nHost: x",
            "http://%zz@secret/",
        ] {
            let error = Url::parse(text).unwrap_err();
            assert!(!error.contains("secret"), "{text}: {error}");
        }
    }

    #[test]
    fn a_reference_is_joined_with_its_url() {
        let base = Url::parse("https://me:pass@h:81/a/b/c?q=1").unwrap();
        for (reference, place, target) in [
            ("", "https h:81", "/a/b/c?q=1"),
            ("#part", "https h:81", "/a/b/c?q=1"),
            ("?x", "https h:81", "/a/b/c?x"),
            ("d", "https h:81", "/a/b/d"),
            ("./d?y", "https h:81", "/a/b/d?y"),
            ("../d/", "https h:81", "/a/d/"),
            ("../../../d", "https h:81", "/d"),
            ("..", "https h:81", "/a/"),
            ("/x y", "https h:81", "/x%20y"),
            ("/x/../y//z", "https h:81", "/y//z"),
            ("d?../e", "https h:81", "/a/b/d?../e"),
            ("//Other/x", "https other:443", "/x"),
            ("https://other", "https other:443", "/"),
            ("/a:b", "https h:81", "/a:b"),
        ] {
            let url = base.join(reference).unwrap();
            let scheme = if url.secure { "https" } else { "http" };
            assert_eq!(format!("{scheme} {}", url.place()), place, "{reference}");
            assert_eq!(url.target, target, "{reference}");
            assert_eq!(url.login, None, "{reference}");
        }
        for reference in [
            "ftp://h/",
            "mailto:a@b",
            "http:/x",
            "/a\r\nb",
            "//:x/",
            // A login, also at the same place and an empty one.
            "https://me:pass@h:81/",
            "http://me@other/",
            "//me@other/",
            "//:pass@other/",
            "//@other/",
            "http://h:81/a",
            "HTTP://other/",
        ] {
            assert!(base.join(reference).is_err(), "{reference:?}");
        }
        let base = Url::parse("http://h/a").unwrap();
        for (reference, secure) in [("http://other/", false), ("https://h/a", true)] {
            assert_eq!(base.join(reference).unwrap().secure, secure, "{reference}");
        }
    }

    #[test]
    fn localhost_and_the_loopback_addresses_are_the_machine_itself() {
        for (host, loopback) in [
            ("localhost", true),
            ("LocalHost.", true),
            ("127.0.0.1", true),
            ("127.255.0.9", true),
            ("[::1]", true),
            ("[0:0:0:0:0:0:0:1]", true),
            ("128.0.0.1", false),
            ("0.0.0.0", false),
            ("[::2]", false),
            ("localhost.example.com", false),
            ("my-localhost", false),
            ("127.0.0.1.example.com", false),
        ] {
            let url = Url::parse(&format!("http://{host}:81/")).unwrap();
            assert_eq!(url.is_loopback(), loopback, "{host}");
        }
    }

    #[test]
    fn the_same_place_has_scheme_host_and_port() {
        let url = Url::parse("https://h/a").unwrap();
        for (other, same) in [
            ("https://H:443/b", true),
            ("https://me@h/", true),
            ("http://h:443/", false),
            ("https://h:444/", false),
            ("https://www.h/", false),
        ] {
            assert_eq!(url.same_place(&Url::parse(other).unwrap()), same, "{other}");
        }
    }

    #[test]
    fn a_name_completes_a_path_that_ends_with_a_slash() {
        for (text, name, target) in [
            ("http://h/in/", "db.sql.gz", "/in/db.sql.gz"),
            ("http://h", "a b?c#d%/\u{e9}", "/a%20b%3Fc%23d%25%2F%C3%A9"),
            ("http://h/in/?key=1/", "x", "/in/x?key=1/"),
            ("http://h/in", "x", "/in"),
            ("http://h/in?key=1/", "x", "/in?key=1/"),
        ] {
            let mut url = Url::parse(text).unwrap();
            url.complete(name);
            assert_eq!(url.target, target, "{text}");
        }
    }

    #[test]
    fn the_authority_leaves_out_the_port_of_the_scheme() {
        for (text, authority, place) in [
            ("https://h/", "h", "h:443"),
            ("https://h:80/", "h:80", "h:80"),
            ("http://[::1]:80/", "[::1]", "[::1]:80"),
        ] {
            let url = Url::parse(text).unwrap();
            assert_eq!(
                (url.authority(), url.place()),
                (authority.to_owned(), place.to_owned())
            );
        }
    }
}

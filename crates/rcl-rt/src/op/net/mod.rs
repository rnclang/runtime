//! The network operations (network.md): the requests `http.get` to
//! `http.delete`, `http.check` and `net.check`, `net.download` and
//! `net.upload`.
//!
//! The client is the module [`net`](crate::net). The operations check the
//! arguments, follow redirections, keep the credentials at the first
//! server, and judge the answer. No message holds more of a URL than its
//! host and its port, and that only if the URL is public.

mod download;
mod port;
mod request;
#[cfg(feature = "world")]
mod scripted;
mod upload;

use std::time::Duration;

pub use download::{Download, NET_DOWNLOAD};
pub use port::{NET_CHECK, Port};
pub use request::{HTTP_CHECK, HTTP_DELETE, HTTP_GET, HTTP_PATCH, HTTP_POST, HTTP_PUT, Http};
pub use upload::{NET_UPLOAD, Upload};

use crate::diag::Code;
use crate::engine::op::ArgError;
use crate::engine::{Args, OpCx, OpInfo, Outcome};
use crate::host::{Failure, Progress};
use crate::message::{Message, public};
use crate::net::{Answer, Client, Content, Request, Url, basic};
use crate::op::fs::check_range;
use crate::say;
use crate::value::Value;

/// `connectTimeout` without the argument: 30 seconds.
const CONNECT_TIMEOUT: i64 = 30_000_000_000;

/// How many redirections are followed without the argument.
const REDIRECTS: i64 = 10;

/// The argument `name`, or Missing if the contract has none.
fn arg<'a>(info: &OpInfo, args: &'a Args, name: &str) -> &'a Value {
    const MISSING: &Value = &Value::MISSING;
    info.arg_index(name).map_or(MISSING, |i| args.get(i))
}

/// The argument `redirects`, or 0 for an operation that follows none.
fn redirects(info: &OpInfo, args: &Args) -> i64 {
    if info.arg_index("redirects").is_none() {
        return 0;
    }
    arg(info, args, "redirects").as_int().unwrap_or(REDIRECTS)
}

/// Whether `text` is a token of HTTP: a name that a header can have.
fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Checks the arguments that the network operations share (network.md,
/// section 4). `url` is the name of the argument that holds the URL.
fn check(info: &OpInfo, args: &Args, url: &'static str) -> Result<(), ArgError> {
    let bad = |name: &'static str, why: Message| {
        Err(ArgError::new(
            info.arg_index(name).unwrap_or_default(),
            say!("{} of {} {}", public(name), public(info.name), why),
        ))
    };
    match arg(info, args, url).as_str().map(Url::parse) {
        Some(Ok(Url {
            login: Some((user, _)),
            ..
        })) if user.contains(':') => {
            return bad(
                url,
                "has a colon in its user name, which ends there in a request".into(),
            );
        }
        Some(Ok(_)) => {}
        Some(Err(why)) => return bad(url, say!("is not a usable URL: {}", public(why))),
        None => return bad(url, "is required".into()),
    }
    if let Some(headers) = arg(info, args, "headers").as_map() {
        let index = info.arg_index("headers").unwrap_or_default();
        for (name, value) in headers.iter() {
            if !is_token(name) {
                return bad(
                    "headers",
                    say!(
                        "has the name {}, which HTTP does not allow",
                        args.quote_name(index, name)
                    ),
                );
            }
            if value
                .as_str()
                .is_some_and(|v| v.contains(['\r', '\n', '\0']))
            {
                return bad(
                    "headers",
                    say!(
                        "has a line break or U+0000 in the value of {}",
                        args.quote_name(index, name)
                    ),
                );
            }
        }
    }
    if arg(info, args, "user")
        .as_str()
        .is_some_and(|user| user.contains(':'))
    {
        return bad(
            "user",
            "has a colon, which ends a user name in a request".into(),
        );
    }
    if arg(info, args, "connectTimeout")
        .as_duration()
        .is_some_and(|limit| limit < 1)
    {
        return bad("connectTimeout", "must be above 0s".into());
    }
    for (name, range) in [
        ("expect", 100..=599),
        ("maxBody", 0..=i64::MAX),
        ("redirects", 0..=i64::MAX),
        ("mode", 0..=0o7777),
    ] {
        if let Some(index) = info.arg_index(name) {
            check_range(info, args, index, range)?;
        }
    }
    Ok(())
}

/// A header of the author.
struct Header {
    name: String,
    value: String,
    /// Whether it goes to the server of the first URL alone: the headers
    /// [`OWN`], and every one whose value is not public.
    own: bool,
}

/// The headers that belong to the server of the first URL whatever their
/// level is: its credentials, and `Host`, which names it.
const OWN: [&str; 3] = ["authorization", "cookie", "host"];

/// The requests of one try: the client with the first URL, the headers and
/// the credentials of the author.
struct Requests<'a> {
    client: Client<'a>,
    first: Url,
    headers: Vec<Header>,
    login: Option<(String, String)>,
    /// Whether the first URL is public.
    public: bool,
    /// Whether a message may name another server. Its address comes from an
    /// answer, so a step with a sensitive result keeps it.
    names_others: bool,
}

impl<'a> Requests<'a> {
    /// The requests to the URL in the argument `url`, whose value passed
    /// [`check`].
    fn new(
        cx: &'a OpCx<'_>,
        info: &OpInfo,
        args: &'a Args,
        url: &str,
    ) -> Result<Requests<'a>, Failure> {
        let text = |name| arg(info, args, name).as_str();
        let mut first = Url::parse(text(url).unwrap_or_default()).map_err(|why| {
            Failure::new(
                Code::INVALID_ARGUMENT,
                Progress::NotStarted,
                say!(
                    "{} of {} is not a usable URL: {}",
                    public(url),
                    public(info.name),
                    public(why)
                ),
            )
        })?;
        // `user` replaces the login of the URL, and `password` alone only
        // its password (network.md, section 4.2).
        let in_url = first.login.take();
        let login = match (text("user"), text("password")) {
            (None, None) => in_url,
            (None, Some(password)) => {
                let (user, _) = in_url.unwrap_or_default();
                Some((user, password.to_owned()))
            }
            (Some(user), password) => {
                Some((user.to_owned(), password.unwrap_or_default().to_owned()))
            }
        };
        let index = info.arg_index("headers");
        let headers = arg(info, args, "headers")
            .as_map()
            .map(|headers| {
                headers
                    .iter()
                    .map(|(name, value)| Header {
                        name: name.to_owned(),
                        value: value.as_str().unwrap_or_default().to_owned(),
                        own: OWN.iter().any(|own| name.eq_ignore_ascii_case(own))
                            || !index.is_some_and(|i| args.public_key(i, name)),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let limit = arg(info, args, "connectTimeout")
            .as_duration()
            .unwrap_or(CONNECT_TIMEOUT);
        let public = info.arg_index(url).is_some_and(|i| args.shows(i));
        Ok(Requests {
            client: Client::new(
                cx.machine,
                cx.watch(),
                text("ca"),
                Duration::from_nanos(limit.unsigned_abs()),
                public,
            )?,
            first,
            headers,
            login,
            public,
            names_others: public && !cx.sensitive,
        })
    }

    /// Sends one request to `url`. What belongs to the server of the first
    /// URL goes to no other place: the user, the password, and the headers
    /// that are its own (network.md, section 4.3).
    fn send(&mut self, method: &str, url: &Url, body: Content<'_>) -> Result<Answer<'a>, Failure> {
        let home = url.same_place(&self.first);
        self.client
            .set_public(if home { self.public } else { self.names_others });
        let mut headers: Vec<(String, String)> = self
            .headers
            .iter()
            .filter(|header| home || !header.own)
            .map(|header| (header.name.clone(), header.value.clone()))
            .collect();
        if let Some((user, password)) = self.login.as_ref().filter(|_| home)
            && !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        {
            headers.push(("Authorization".to_owned(), basic(user, password)));
        }
        self.client.send(Request {
            method,
            url,
            headers: &headers,
            body,
        })
    }

    /// Sends a `GET` to the first URL and follows up to `most`
    /// redirections. A redirection that is not followed is the answer, and
    /// the text beside it says why. The text quotes nothing of the answer.
    fn get(&mut self, most: i64) -> Result<(Answer<'a>, Option<&'static str>), Failure> {
        let mut url = self.first.clone();
        let mut left = most;
        loop {
            let answer = self.send("GET", &url, Content::None)?;
            if !matches!(answer.status, 301 | 302 | 303 | 307 | 308) {
                return Ok((answer, None));
            }
            let location = answer.headers.iter().find(|(name, _)| name == "location");
            let next = match location {
                _ if left <= 0 => Err("it is one more than redirects allows"),
                Some((_, to)) => url.join(to),
                None => Err("it has no header Location"),
            };
            match next {
                Ok(next) => url = next,
                Err(why) => return Ok((answer, Some(why))),
            }
            left -= 1;
        }
    }
}

/// What a server answered, as far as the result of an operation needs it.
#[derive(Default)]
struct Got {
    status: i64,
    /// The headers in their order, with names in lower case.
    headers: Vec<(String, String)>,
    /// The body: at most one byte more than `maxBody`.
    body: Vec<u8>,
    /// Why the answer is a redirection that was not followed.
    stayed: Option<&'static str>,
}

impl Got {
    /// The headers as a value. Headers with one name are joined with `, `.
    fn headers(&self) -> Value {
        let mut joined: Vec<(&str, String)> = Vec::new();
        for (name, value) in &self.headers {
            match joined.iter_mut().find(|(n, _)| n == name) {
                Some((_, all)) => {
                    all.push_str(", ");
                    all.push_str(value);
                }
                None => joined.push((name, value.clone())),
            }
        }
        let entries = joined
            .into_iter()
            .map(|(name, value)| (Value::str(name), Value::string(value)))
            .collect();
        Value::map(entries).unwrap_or(Value::NULL)
    }

    /// The failure `RCL5503`, unless the status is `expect`, or from 200 to
    /// 299 without that argument.
    fn judge(&self, info: &OpInfo, args: &Args) -> Option<Failure> {
        let accepted = match arg(info, args, "expect").as_int() {
            Some(expect) => self.status == expect,
            None => (200..=299).contains(&self.status),
        };
        (!accepted).then(|| unaccepted(self.status, self.stayed))
    }
}

/// An answer whose status is not accepted. `stayed` says why the answer is a
/// redirection that was not followed.
fn unaccepted(status: i64, stayed: Option<&'static str>) -> Failure {
    let mut message = say!("the server answered with the status {}", status);
    if let Some(why) = stayed {
        message.push(", and the redirection was not followed: ");
        message.push(why);
    }
    Failure::new(Code::UNACCEPTED_STATUS, Progress::Completed, message)
}

/// The end of a try that has no answer: `changed` as after a success,
/// unless nothing started.
fn unanswered(failure: Failure, changed: Option<bool>) -> Outcome {
    let changed = match failure.progress {
        Progress::NotStarted => Some(false),
        _ => changed,
    };
    Outcome::failure(failure, changed)
}

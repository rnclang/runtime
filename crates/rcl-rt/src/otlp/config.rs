//! Where the export goes: the variables of the environment (otlp.md,
//! section 1).

use std::ffi::{OsStr, OsString};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::net::{Url, trust};

/// Where the signals of a run go.
#[derive(Clone, Debug)]
pub struct Config {
    /// Where the spans go, unless they are turned off.
    pub(super) traces: Option<Target>,
    /// Where the log records go, unless they are turned off.
    pub(super) logs: Option<Target>,
    /// The attributes of the resource.
    pub(super) resource: Vec<(String, String)>,
    /// The span around the run.
    pub(super) parent: Option<Parent>,
}

/// Where the batches of one signal go.
#[derive(Clone, Debug)]
pub(super) struct Target {
    pub(super) url: Url,
    /// Whether the batches are JSON and not Protobuf.
    pub(super) json: bool,
    pub(super) headers: Vec<(String, String)>,
    /// The certificates that take the place of those of the machine, as PEM.
    pub(super) ca: Option<String>,
    /// The time for a batch with all of its tries.
    pub(super) timeout: Duration,
}

/// The span that `TRACEPARENT` names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Parent {
    pub(super) trace: [u8; 16],
    pub(super) span: [u8; 8],
    pub(super) state: String,
}

/// The variables with headers, which often hold a token. The processes of
/// the scenario do not get them (otlp.md, section 1).
const PRIVATE: [&str; 3] = [
    "OTEL_EXPORTER_OTLP_HEADERS",
    "OTEL_EXPORTER_OTLP_TRACES_HEADERS",
    "OTEL_EXPORTER_OTLP_LOGS_HEADERS",
];

/// Whether a run of this process sends to a collector. A host that embeds
/// programs keeps its environment, so the start of a process looks here.
static USED: AtomicBool = AtomicBool::new(false);

/// Whether the variable `name` holds headers of a run of this process.
pub(crate) fn private(name: &OsStr) -> bool {
    USED.load(Ordering::Relaxed) && PRIVATE.iter().any(|private| name == *private)
}

/// Reads the variables and collects what is wrong with them.
struct Reader<'a> {
    var: &'a dyn Fn(&str) -> Option<OsString>,
    file: &'a dyn Fn(&str) -> io::Result<String>,
    errors: Vec<String>,
}

impl Config {
    /// The configuration that the environment of the program gives, or what
    /// is wrong with it, for people. No text holds the value of a header.
    pub fn of_environment() -> Result<Config, Vec<String>> {
        let config = Config::read(&|name| std::env::var_os(name), &|path| {
            std::fs::read_to_string(path)
        })?;
        USED.store(true, Ordering::Relaxed);
        Ok(config)
    }

    /// The configuration that the variables of `var` give. `file` reads a
    /// file that one of them names.
    pub fn read(
        var: &dyn Fn(&str) -> Option<OsString>,
        file: &dyn Fn(&str) -> io::Result<String>,
    ) -> Result<Config, Vec<String>> {
        let mut reader = Reader {
            var,
            file,
            errors: Vec::new(),
        };
        let traces = reader.target("TRACES", "v1/traces");
        let logs = reader.target("LOGS", "v1/logs");
        let mut resource = reader.pairs("OTEL_RESOURCE_ATTRIBUTES", false);
        let name = reader.text("OTEL_SERVICE_NAME");
        match (
            resource.iter_mut().find(|(key, _)| key == "service.name"),
            name,
        ) {
            (Some(given), Some(name)) => given.1 = name,
            (Some(_), None) => {}
            (None, name) => resource.insert(
                0,
                (
                    "service.name".to_owned(),
                    name.unwrap_or_else(|| "runcil".to_owned()),
                ),
            ),
        }
        let parent = reader.parent();
        // The two signals share variables, and so their errors.
        let mut errors = reader.errors;
        let mut seen = std::collections::BTreeSet::new();
        errors.retain(|e| seen.insert(e.clone()));
        if errors.is_empty() {
            Ok(Config {
                traces,
                logs,
                resource,
                parent,
            })
        } else {
            Err(errors)
        }
    }
}

impl Reader<'_> {
    /// The text of a variable. An empty one counts as one that is not set.
    fn text(&mut self, name: &str) -> Option<String> {
        match (self.var)(name)?.into_string() {
            Ok(text) => Some(text).filter(|t| !t.is_empty()),
            Err(_) => {
                self.errors.push(format!("{name} is not valid UTF-8"));
                None
            }
        }
    }

    /// The setting `end` for a signal: the name of the variable that gives
    /// it, and its text.
    fn setting(&mut self, signal: &str, end: &str) -> Option<(String, String)> {
        [
            format!("OTEL_EXPORTER_OTLP_{signal}_{end}"),
            format!("OTEL_EXPORTER_OTLP_{end}"),
        ]
        .into_iter()
        .find_map(|name| self.text(&name).map(|text| (name, text)))
    }

    fn target(&mut self, signal: &str, path: &str) -> Option<Target> {
        let exporter = format!("OTEL_{signal}_EXPORTER");
        match self.text(&exporter).as_deref() {
            None | Some("otlp") => {}
            Some("none") => return None,
            Some(other) => {
                self.errors
                    .push(format!("{exporter} takes otlp or none, not {other:?}"));
                return None;
            }
        }
        for end in ["CLIENT_KEY", "CLIENT_CERTIFICATE"] {
            if let Some((name, _)) = self.setting(signal, end) {
                self.errors.push(format!(
                    "{name} is not supported: runcil sends no client certificate"
                ));
            }
        }
        let url = self.url(signal, path);
        let json = match self.setting(signal, "PROTOCOL") {
            None => false,
            Some((_, text)) if text == "http/protobuf" => false,
            Some((_, text)) if text == "http/json" => true,
            Some((name, text)) => {
                self.errors.push(format!(
                    "{name} takes http/protobuf or http/json, not {text:?}"
                ));
                false
            }
        };
        let general = PRIVATE[0];
        let own = format!("OTEL_EXPORTER_OTLP_{signal}_HEADERS");
        let own = if self.text(&own).is_some() {
            &own
        } else {
            general
        };
        let headers = self.pairs(own, true);
        let ca = self
            .setting(signal, "CERTIFICATE")
            .and_then(|(name, path)| match (self.file)(&path) {
                Ok(text) if trust::usable(&text) => Some(text),
                Ok(_) => {
                    self.errors
                        .push(format!("{name}: the file {path} has no usable certificate"));
                    None
                }
                Err(e) => {
                    self.errors
                        .push(format!("{name}: the file {path} cannot be read: {e}"));
                    None
                }
            });
        let timeout = match self.setting(signal, "TIMEOUT") {
            None => 10_000,
            Some((name, text)) => text
                .parse::<u32>()
                .ok()
                .filter(|ms| *ms > 0)
                .unwrap_or_else(|| {
                    self.errors
                        .push(format!("{name} takes a number of milliseconds above 0"));
                    1
                }),
        };
        Some(Target {
            url: url?,
            json,
            headers,
            ca,
            timeout: Duration::from_millis(timeout.into()),
        })
    }

    /// The URL of a signal: the one of its own variable as it is, or `path`
    /// below the base URL.
    fn url(&mut self, signal: &str, path: &str) -> Option<Url> {
        let own = format!("OTEL_EXPORTER_OTLP_{signal}_ENDPOINT");
        let (name, text) = match self.text(&own) {
            Some(text) => (own, text),
            None => {
                let name = "OTEL_EXPORTER_OTLP_ENDPOINT".to_owned();
                let base = self
                    .text(&name)
                    .unwrap_or_else(|| "http://localhost:4318".to_owned());
                if base.contains(['?', '#']) {
                    self.errors
                        .push(format!("{name} is a base URL, so it has no query"));
                    return None;
                }
                let text = format!("{}/{path}", base.trim_end_matches('/'));
                (name, text)
            }
        };
        match Url::parse(&text) {
            Ok(url) if url.login.is_some() => {
                self.errors.push(format!(
                    "{name} has a user name: give it as a header in {}",
                    PRIVATE[0]
                ));
                None
            }
            Ok(url) => Some(url),
            Err(why) => {
                self.errors.push(format!("{name} is not usable: {why}"));
                None
            }
        }
    }

    /// Pairs `name=value` with commas between them. A value is
    /// percent-encoded. `header` asks for what a header can be.
    fn pairs(&mut self, variable: &str, header: bool) -> Vec<(String, String)> {
        let Some(text) = self.text(variable) else {
            return Vec::new();
        };
        let mut pairs = Vec::new();
        for (i, part) in text.split(',').enumerate() {
            if part.trim().is_empty() {
                continue;
            }
            let pair = part.split_once('=').and_then(|(name, value)| {
                let name = name.trim();
                let value = decode(value.trim())?;
                let token = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
                let fits = if header {
                    name.chars().all(token) && !value.chars().any(char::is_control)
                } else {
                    true
                };
                (!name.is_empty() && fits).then(|| (name.to_owned(), value))
            });
            match pair {
                Some(pair) => pairs.push(pair),
                // The text can hold a token, so no message shows it.
                None => self.errors.push(format!(
                    "{variable}: the entry {} is not name=value with a percent-encoded value",
                    i + 1
                )),
            }
        }
        pairs
    }

    /// The span of `TRACEPARENT`. One that is not valid counts as not set.
    fn parent(&mut self) -> Option<Parent> {
        let text = (self.var)("TRACEPARENT")?.into_string().ok()?;
        let mut parts = text.trim().split('-');
        let version = hex::<1>(parts.next()?)?;
        let trace = hex::<16>(parts.next()?)?;
        let span = hex::<8>(parts.next()?)?;
        hex::<1>(parts.next()?)?;
        let more = parts.next().is_some();
        if version[0] == 0xff || (version[0] == 0 && more) {
            return None;
        }
        if trace == [0; 16] || span == [0; 8] {
            return None;
        }
        let state = (self.var)("TRACESTATE").and_then(|s| s.into_string().ok());
        Some(Parent {
            trace,
            span,
            state: state
                .filter(|s| !s.chars().any(char::is_control))
                .unwrap_or_default(),
        })
    }
}

/// The bytes of `2 * N` digits in lower case.
pub(super) fn hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let text = text.as_bytes();
    if text.len() != 2 * N {
        return None;
    }
    let mut bytes = [0; N];
    for (byte, pair) in bytes.iter_mut().zip(text.chunks(2)) {
        *byte = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(bytes)
}

/// Text without its percent-encoding.
fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, more)) = rest.split_first() {
        rest = more;
        if first == b'%' {
            let digits = std::str::from_utf8(more.get(..2)?).ok()?;
            bytes.push(hex::<1>(&digits.to_ascii_lowercase())?[0]);
            rest = &more[2..];
        } else {
            bytes.push(first);
        }
    }
    String::from_utf8(bytes).ok()
}

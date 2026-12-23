//! The channel to the harness: one JSON object on one line each way, one
//! request at a time (conformance/README.md, "The world protocol").
//!
//! The program writes a request and reads its answer before it writes the
//! next one, also when steps run at the same time, so one lock covers both.
//! A channel that fails once is broken for good: the harness ended, or it
//! wrote something that is not an answer. A request then gives no answer,
//! and the program never exits on its own here; the callers end the run.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use crate::diag::Code;
use crate::value::json::{self, Json};
use crate::value::{Type, Value, notation};

/// The two file descriptors of `RUNCIL_WORLD`, behind one lock.
#[derive(Debug)]
pub(crate) struct Channel {
    io: Mutex<Io>,
    broken: AtomicBool,
}

#[derive(Debug)]
struct Io {
    answers: BufReader<File>,
    requests: File,
}

impl Channel {
    /// A channel that reads answers from `answers` and writes requests to
    /// `requests`.
    pub(crate) fn new(answers: File, requests: File) -> Channel {
        Channel {
            io: Mutex::new(Io {
                answers: BufReader::new(answers),
                requests,
            }),
            broken: AtomicBool::new(false),
        }
    }

    /// Whether a request failed: the channel gives no more answers.
    pub(crate) fn broken(&self) -> bool {
        self.broken.load(Ordering::SeqCst)
    }

    /// Marks the channel broken after an answer that breaks the protocol.
    pub(crate) fn break_off(&self) {
        self.broken.store(true, Ordering::SeqCst);
    }

    /// Writes one request and reads its answer, or gives `None` if the
    /// channel is broken: it could not be written, it ended, or the line
    /// that came back is not a JSON object.
    pub(crate) fn request(&self, request: Request) -> Option<Answer> {
        if self.broken() {
            return None;
        }
        let mut io = self.io.lock().unwrap_or_else(PoisonError::into_inner);
        if self.broken() {
            return None;
        }
        let mut line = request.0;
        line.push_str("}\n");
        let mut text = String::new();
        let read = io
            .requests
            .write_all(line.as_bytes())
            .and_then(|()| io.requests.flush())
            .and_then(|()| io.answers.read_line(&mut text));
        let answer = match read {
            Ok(n) if n > 0 && text.ends_with('\n') => match json::parse(&text[..text.len() - 1]) {
                Ok(Json::Object(members)) => Some(Answer(members)),
                _ => None,
            },
            _ => None,
        };
        if answer.is_none() {
            self.break_off();
        }
        answer
    }
}

/// A request that is being written: an open JSON object that starts with
/// its key `request`.
#[derive(Debug)]
pub(crate) struct Request(String);

impl Request {
    /// A request of the kind `kind`, such as `call`.
    pub(crate) fn new(kind: &str) -> Request {
        let mut text = String::from("{\"request\":");
        json::write_str(&mut text, kind);
        Request(text)
    }

    fn key(&mut self, key: &str) {
        self.0.push(',');
        json::write_str(&mut self.0, key);
        self.0.push(':');
    }

    /// Adds a string.
    pub(crate) fn text(mut self, key: &str, value: &str) -> Request {
        self.key(key);
        json::write_str(&mut self.0, value);
        self
    }

    /// Adds a value in the notation of values.md, section 16.
    pub(crate) fn value(mut self, key: &str, value: &Value) -> Request {
        self.key(key);
        notation::write_to(&mut self.0, value);
        self
    }

    /// Adds an object of named values in the notation, without the values
    /// that are Missing: an argument or a setting that is not given.
    pub(crate) fn object<'v>(
        mut self,
        key: &str,
        members: impl IntoIterator<Item = (&'v str, &'v Value)>,
    ) -> Request {
        self.key(key);
        self.0.push('{');
        let mut first = true;
        for (name, value) in members {
            if value.is_missing() {
                continue;
            }
            if !first {
                self.0.push(',');
            }
            first = false;
            json::write_str(&mut self.0, name);
            self.0.push(':');
            notation::write_to(&mut self.0, value);
        }
        self.0.push('}');
        self
    }
}

/// An answer of the harness: the members of its object.
#[derive(Debug)]
pub(crate) struct Answer(Vec<(String, Json)>);

impl Answer {
    /// The member `key`.
    pub(crate) fn get(&self, key: &str) -> Option<&Json> {
        member(&self.0, key)
    }
}

/// The member `key` of the members of an object.
pub(crate) fn member<'j>(members: &'j [(String, Json)], key: &str) -> Option<&'j Json> {
    members.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// A duration in the notation, in nanoseconds.
pub(crate) fn duration(doc: &Json) -> Option<i64> {
    notation::from_json(doc, &Type::Duration)
        .ok()?
        .as_duration()
}

/// The code and the message of a `failure`: `{"code": "RCL5102",
/// "message": "..."}`, where the message may be absent.
pub(crate) fn failure(doc: &Json) -> Option<(Code, String)> {
    let Json::Object(members) = doc else {
        return None;
    };
    let Some(Json::String(code)) = member(members, "code") else {
        return None;
    };
    let number = code.strip_prefix("RCL")?;
    if number.len() != 4 || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let message = match member(members, "message") {
        Some(Json::String(text)) => text.clone(),
        _ => String::new(),
    };
    Some((Code(number.parse().ok()?), message))
}

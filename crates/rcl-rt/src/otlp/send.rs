//! The delivery of batches to a collector (otlp.md, section 5).
//!
//! Each signal has a lane: a queue and a thread that sends what is in it. The
//! run only puts items into the queue, so it never waits for a collector.

use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::config::Target;
use super::encode::{Common, Signal};
use crate::clock::{Clock, SystemClock, Watch};
use crate::engine::Level;
use crate::host::local::Local;
use crate::net::{Answer, Client, Content, Request};
use crate::value::json::{self, Json};

/// How many items a lane keeps. New ones are lost while it is full.
const KEPT: usize = 8192;
/// The most items of a batch.
const BATCH: usize = 512;
/// How long an item waits for others.
const PAUSE: Duration = Duration::from_secs(5);
/// The longest pause between two tries, whatever the collector asks for.
const PATIENCE: Duration = Duration::from_secs(600);
/// The most bytes that are read of the body of an answer.
const ANSWER_MAX: u64 = 64 * 1024;

/// The queue of a signal and its thread.
pub(super) struct Lane<T> {
    shared: Arc<Shared<T>>,
}

struct Shared<T> {
    state: Mutex<State<T>>,
    changed: Condvar,
    /// The clock of the requests. Its cancellation ends the one that runs.
    clock: SystemClock,
}

struct State<T> {
    items: VecDeque<T>,
    /// When everything must be sent, once the run has ended.
    until: Option<Instant>,
    /// Whether the thread has ended.
    ended: bool,
    /// How many items are on their way.
    flying: u64,
    lost: u64,
    /// Why the last batch was not taken.
    reason: Option<String>,
}

/// What did not reach the collector.
pub(super) struct Lost {
    pub(super) count: u64,
    pub(super) reason: Option<String>,
}

impl<T> Shared<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(
        &self,
        state: MutexGuard<'a, State<T>>,
        time: Duration,
    ) -> MutexGuard<'a, State<T>> {
        self.changed
            .wait_timeout(state, time)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }
}

impl<T: Signal> Lane<T> {
    /// Starts the thread of a lane.
    pub(super) fn start(target: Target, common: Common) -> Lane<T> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                items: VecDeque::new(),
                until: None,
                ended: false,
                flying: 0,
                lost: 0,
                reason: None,
            }),
            changed: Condvar::new(),
            clock: SystemClock::new(),
        });
        let own = Arc::clone(&shared);
        std::thread::spawn(move || {
            serve(&own, &target, &common);
            let mut state = own.lock();
            state.ended = true;
            own.changed.notify_all();
        });
        Lane { shared }
    }

    /// Puts an item into the queue.
    pub(super) fn put(&self, item: T) {
        let mut state = self.shared.lock();
        if state.items.len() >= KEPT {
            state.lost += 1;
            let full = "too many of them were waiting";
            state.reason.get_or_insert_with(|| full.to_owned());
            return;
        }
        state.items.push_back(item);
        // The thread waits for the first item and for a whole batch.
        if state.items.len() == 1 || state.items.len() >= BATCH {
            self.shared.changed.notify_all();
        }
    }

    /// Says that no more items come, and that the rest has to be sent until
    /// `until`.
    pub(super) fn close(&self, until: Instant) {
        self.shared.lock().until = Some(until);
        self.shared.changed.notify_all();
    }

    /// Waits until everything is sent, until the time of [`Lane::close`] is
    /// over, or until `stop` says so. Says what is lost.
    pub(super) fn finish(&self, stop: &dyn Fn() -> bool) -> Lost {
        let mut state = self.shared.lock();
        while !state.ended && !stop() && state.until.is_none_or(|until| Instant::now() < until) {
            state = self.shared.wait(state, Duration::from_millis(50));
        }
        self.shared.clock.canceler().request();
        Lost {
            count: state.lost + state.flying + state.items.len() as u64,
            reason: state.reason.clone(),
        }
    }
}

/// Sends the items of a lane until the run has ended and nothing is left.
fn serve<T: Signal>(shared: &Shared<T>, target: &Target, common: &Common) {
    let mut since = None;
    // Until when a collector that is busy gets nothing, while the run goes on.
    let mut rest: Option<Instant> = None;
    let mut state = shared.lock();
    loop {
        if state.items.is_empty() {
            if state.until.is_some() {
                return;
            }
            since = None;
            state = shared.wait(state, PAUSE);
            continue;
        }
        let first = *since.get_or_insert_with(Instant::now);
        let resting = rest.map_or(Duration::ZERO, |rest| {
            rest.saturating_duration_since(Instant::now())
        });
        let wait = match state.items.len() < BATCH {
            true => resting.max(PAUSE.saturating_sub(first.elapsed())),
            false => resting,
        };
        if state.until.is_none() && !wait.is_zero() {
            state = shared.wait(state, wait);
            continue;
        }
        since = None;
        let count = state.items.len().min(BATCH);
        let batch: Vec<T> = state.items.drain(..count).collect();
        let closing = state.until;
        state.flying = batch.len() as u64;
        drop(state);
        let limit = Instant::now() + target.timeout;
        let limit = closing.map_or(limit, |until| until.min(limit));
        let sent = send(shared, target, common, &batch, limit);
        state = shared.lock();
        state.flying = 0;
        match sent {
            Ok(None) => {}
            // The collector took the batch without some items.
            Ok(Some((count, reason))) => {
                state.lost += count;
                state.reason = Some(reason);
            }
            Err(Refused { again, reason }) => {
                state.reason = Some(reason);
                rest = again.map(|wait| Instant::now() + wait);
                let again = again.is_some();
                if again && closing.is_none() {
                    // The batch goes with the next one, and what has no room
                    // is lost.
                    for item in batch.into_iter().rev() {
                        if state.items.len() < KEPT {
                            state.items.push_front(item);
                        } else {
                            state.lost += 1;
                        }
                    }
                    since = Some(Instant::now());
                } else {
                    state.lost += batch.len() as u64;
                }
                if again && closing.is_some() {
                    state.lost += state.items.len() as u64;
                    state.items.clear();
                }
            }
        }
    }
}

/// A batch that the collector did not take.
struct Refused {
    /// After which time the same batch can be sent again, if it can.
    again: Option<Duration>,
    reason: String,
}

/// The items that a collector refused of a batch that it took, with its
/// reason.
type Rejected = Option<(u64, String)>;

/// Sends a batch until `limit`, with new tries for a failure that can pass.
fn send<T: Signal>(
    shared: &Shared<T>,
    target: &Target,
    common: &Common,
    batch: &[T],
    limit: Instant,
) -> Result<Rejected, Refused> {
    let body = if target.json {
        T::request_json(common, batch)
    } else {
        T::request(common, batch)
    };
    let mut pause = Duration::from_secs(1);
    loop {
        let left = limit.saturating_duration_since(Instant::now());
        let (reason, wait) = match post(&shared.clock, target, &body, left) {
            Ok(answer) if (200..300).contains(&answer.status) => {
                return Ok(rejected(answer, target.json));
            }
            Ok(answer) => {
                let status = answer.status;
                let reason = format!("the collector answered with the status {status}");
                if !matches!(status, 408 | 429 | 502 | 503 | 504) {
                    return Err(Refused {
                        again: None,
                        reason,
                    });
                }
                let after = answer
                    .headers
                    .iter()
                    .find(|(name, _)| name == "retry-after");
                let after = after.and_then(|(_, value)| value.trim().parse().ok());
                (reason, after.map(Duration::from_secs))
            }
            Err(reason) => (reason, None),
        };
        // A collector can ask for more patience, and not for less.
        let wait = wait.unwrap_or_default().clamp(pause, PATIENCE);
        pause = (pause * 2).min(PATIENCE);
        let left = limit.saturating_duration_since(Instant::now());
        if wait >= left || shared.clock.canceled() {
            return Err(Refused {
                again: Some(wait),
                reason,
            });
        }
        shared
            .clock
            .sleep(i64::try_from(wait.as_nanos()).unwrap_or(i64::MAX));
    }
}

/// Makes one request.
fn post<'a>(
    clock: &'a SystemClock,
    target: &'a Target,
    body: &[u8],
    left: Duration,
) -> Result<Answer<'a>, String> {
    let nanos = i64::try_from(left.as_nanos()).unwrap_or(i64::MAX);
    let watch = Watch {
        clock,
        deadline: Some(clock.elapsed().saturating_add(nanos)),
    };
    let kind = if target.json {
        "application/json"
    } else {
        "application/x-protobuf"
    };
    let mut headers = vec![("Content-Type".to_owned(), kind.to_owned())];
    let own = target.headers.iter();
    headers.extend(
        own.filter(|(name, _)| !name.eq_ignore_ascii_case("content-type"))
            .cloned(),
    );
    let request = Request {
        method: "POST",
        url: &target.url,
        headers: &headers,
        body: Content::Bytes(body),
    };
    Client::new(&Local, watch, target.ca.as_deref(), left, true)
        .and_then(|mut client| client.send(request))
        .map_err(|failure| failure.message.shown(Level::Public).to_string())
}

/// What the answer to a batch that was taken says about refused items.
fn rejected(answer: Answer<'_>, as_json: bool) -> Rejected {
    let mut body = Vec::new();
    let read = answer.body.take(ANSWER_MAX).read_to_end(&mut body);
    // The batch was taken, so an answer that breaks off does not matter.
    read.ok()?;
    let (count, message) = if as_json {
        let text = String::from_utf8(body).ok()?;
        let doc = json::parse(&text).ok()?;
        let success = member(&doc, "partialSuccess")?;
        let count = ["rejectedSpans", "rejectedLogRecords"]
            .iter()
            .find_map(|name| member(success, name))?;
        let count = match count {
            Json::Number(text) | Json::String(text) => text.parse().ok()?,
            _ => return None,
        };
        let message = match member(success, "errorMessage") {
            Some(Json::String(text)) => text.clone(),
            _ => String::new(),
        };
        (count, message)
    } else {
        partial(&body)?
    };
    // The message comes from another program: one line that is not long.
    let message: String = message
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    (count > 0).then(|| {
        let reason = if message.is_empty() {
            "the collector refused them".to_owned()
        } else {
            format!("the collector refused them: {message}")
        };
        (count, reason)
    })
}

fn member<'a>(doc: &'a Json, name: &str) -> Option<&'a Json> {
    match doc {
        Json::Object(members) => members.iter().find(|(key, _)| key == name).map(|(_, v)| v),
        _ => None,
    }
}

/// The number of refused items and the message of an answer in Protobuf: the
/// fields 1 and 2 of the message in the field 1.
fn partial(body: &[u8]) -> Option<(u64, String)> {
    let mut count = 0;
    let mut message = String::new();
    let mut fields = Fields(body);
    while let Some((number, value)) = fields.next() {
        let (1, Part::Bytes(inner)) = (number, value) else {
            continue;
        };
        let mut fields = Fields(inner);
        while let Some((number, value)) = fields.next() {
            match (number, value) {
                (1, Part::Number(n)) => count = n,
                (2, Part::Bytes(text)) => message = String::from_utf8_lossy(text).into_owned(),
                _ => {}
            }
        }
    }
    Some((count, message))
}

/// The fields of a message in Protobuf. It ends at the first one that is not
/// valid.
struct Fields<'a>(&'a [u8]);

enum Part<'a> {
    Number(u64),
    Bytes(&'a [u8]),
    /// A number of 32 or 64 bits, which no message that is read here has.
    Other,
}

impl<'a> Fields<'a> {
    fn varint(&mut self) -> Option<u64> {
        let mut n = 0;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = self.0.split_first()?;
            self.0 = rest;
            n |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Some(n);
            }
        }
        None
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (part, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(part)
    }

    fn next(&mut self) -> Option<(u64, Part<'a>)> {
        let tag = self.varint()?;
        let part = match tag & 7 {
            0 => Part::Number(self.varint()?),
            1 => self.take(8).map(|_| Part::Other)?,
            2 => {
                let n = usize::try_from(self.varint()?).ok()?;
                Part::Bytes(self.take(n)?)
            }
            5 => self.take(4).map(|_| Part::Other)?,
            _ => return None,
        };
        Some((tag >> 3, part))
    }
}

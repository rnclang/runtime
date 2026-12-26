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
use crate::value::parse_datetime;

/// How many items a lane keeps. New ones are lost while it is full.
const KEPT: usize = 8192;
/// How many bytes the texts of the items have that a lane keeps. An item that
/// has more alone finds room in an empty lane.
const KEPT_BYTES: usize = 32 * 1024 * 1024;
/// The most items of a batch.
const BATCH: usize = 512;
/// How many bytes the texts of a batch have at most, unless it is one item. A
/// collector refuses a request that is too large.
const BATCH_BYTES: usize = 4 * 1024 * 1024;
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
    /// The bytes of the items.
    bytes: usize,
    /// When everything must be sent, once the run has ended.
    until: Option<Instant>,
    /// Whether the thread has ended.
    ended: bool,
    /// How many items are on their way, and their bytes.
    flying: u64,
    flying_bytes: usize,
    lost: u64,
    /// Why the last batch was not taken.
    reason: Option<String>,
}

/// What did not reach the collector.
pub(super) struct Lost {
    pub(super) count: u64,
    pub(super) reason: Option<String>,
}

impl<T: Signal> State<T> {
    /// Whether there is room for an item of `size` bytes.
    fn room(&self, size: usize) -> bool {
        let bytes = self.bytes + self.flying_bytes;
        let fits = bytes == 0 || bytes.saturating_add(size) <= KEPT_BYTES;
        fits && self.items.len() < KEPT
    }

    /// Whether the items are enough for a batch.
    fn full(&self) -> bool {
        self.items.len() >= BATCH || self.bytes >= BATCH_BYTES
    }

    /// Takes the next batch, which is then on its way.
    fn batch(&mut self) -> Vec<T> {
        let mut bytes = 0;
        let fits = |item: &&T| {
            let first = bytes == 0;
            bytes += item.size();
            first || bytes <= BATCH_BYTES
        };
        let count = self.items.iter().take(BATCH).take_while(fits).count();
        let batch: Vec<T> = self.items.drain(..count.max(1)).collect();
        self.flying = batch.len() as u64;
        self.flying_bytes = batch.iter().map(Signal::size).sum();
        self.bytes -= self.flying_bytes;
        batch
    }

    fn lose(&mut self, count: u64) {
        self.lost = self.lost.saturating_add(count);
    }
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
                bytes: 0,
                until: None,
                ended: false,
                flying: 0,
                flying_bytes: 0,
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
        let size = item.size();
        if !state.room(size) {
            state.lose(1);
            let full = "too many of them were waiting";
            state.reason.get_or_insert_with(|| full.to_owned());
            return;
        }
        state.bytes += size;
        state.items.push_back(item);
        // The thread waits for the first item and for a whole batch.
        if state.items.len() == 1 || state.full() {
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
        // The thread can stand in a pause.
        self.shared.changed.notify_all();
        let left = state.flying + state.items.len() as u64;
        Lost {
            count: state.lost.saturating_add(left),
            reason: state.reason.clone(),
        }
    }
}

/// Sends the items of a lane until the run has ended and nothing is left.
fn serve<T: Signal>(shared: &Shared<T>, target: &Target, common: &Common) {
    let mut since = None;
    // Until when a collector that did not take the last batch gets nothing,
    // while the run goes on.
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
        let wait = match state.full() {
            true => resting,
            false => resting.max(PAUSE.saturating_sub(first.elapsed())),
        };
        if state.until.is_none() && !wait.is_zero() {
            state = shared.wait(state, wait);
            continue;
        }
        since = None;
        let batch = state.batch();
        let closing = state.until;
        drop(state);
        let limit = Instant::now() + target.timeout;
        let limit = closing.map_or(limit, |until| until.min(limit));
        let tries = match (closing, rest) {
            (None, _) => Tries::WhileOpen,
            (Some(_), None) => Tries::All,
            // The collector had its pauses.
            (Some(_), Some(_)) => Tries::Last,
        };
        let sent = send(shared, target, common, &batch, limit, tries);
        state = shared.lock();
        state.flying = 0;
        state.flying_bytes = 0;
        rest = None;
        match sent {
            Ok(None) => {}
            // The collector took the batch without some items.
            Ok(Some((count, reason))) => {
                state.lose(count.min(batch.len() as u64));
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
                        let size = item.size();
                        if state.room(size) {
                            state.bytes += size;
                            state.items.push_front(item);
                        } else {
                            state.lose(1);
                        }
                    }
                    since = Some(Instant::now());
                } else {
                    state.lose(batch.len() as u64);
                }
                if again && closing.is_some() {
                    let left = state.items.len() as u64;
                    state.lose(left);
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

/// How often a batch is sent whose failure can pass.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tries {
    /// Until the time is over, or the run ends in a pause.
    WhileOpen,
    /// Until the time is over.
    All,
    /// Once.
    Last,
}

/// Sends a batch until `limit`, with new tries for a failure that can pass.
fn send<T: Signal>(
    shared: &Shared<T>,
    target: &Target,
    common: &Common,
    batch: &[T],
    limit: Instant,
    tries: Tries,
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
                let now = shared.clock.now().secs;
                (reason, after.and_then(|(_, value)| retry_after(value, now)))
            }
            Err(reason) => (reason, None),
        };
        // A collector can ask for more patience, and not for less.
        let wait = wait.unwrap_or_default().clamp(pause, PATIENCE);
        pause = (pause * 2).min(PATIENCE);
        let end = Instant::now() + wait;
        let closed = |state: &State<T>| tries == Tries::WhileOpen && state.until.is_some();
        let mut state = shared.lock();
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if tries == Tries::Last || end >= limit || closed(&state) || shared.clock.canceled() {
                return Err(Refused {
                    again: Some(left),
                    reason,
                });
            }
            if left.is_zero() {
                break;
            }
            state = shared.wait(state, left);
        }
    }
}

/// The pause that the header `Retry-After` asks for: a number of seconds, or
/// a date (RFC 9110, section 10.2.3). `now` is the time of this computer.
fn retry_after(value: &str, now: i64) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse() {
        return Some(Duration::from_secs(seconds));
    }
    let until = http_date(value)?;
    Some(Duration::from_secs(
        u64::try_from(until.saturating_sub(now)).unwrap_or(0),
    ))
}

/// The seconds since 1970 of a date in the form that every sender uses:
/// `Sun, 06 Nov 1994 08:49:37 GMT`.
fn http_date(text: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (_, date) = text.split_once(", ")?;
    let parts: Vec<&str> = date.split(' ').collect();
    let [day, month, year, time, "GMT"] = parts[..] else {
        return None;
    };
    let month = MONTHS.iter().position(|name| *name == month)? + 1;
    let (secs, _) = parse_datetime(&format!("{year}-{month:02}-{day}T{time}Z"))?;
    Some(secs)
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

#[cfg(test)]
mod tests {
    use super::super::encode::{Record, Severity};
    use super::{BATCH, BATCH_BYTES, Duration, KEPT_BYTES, Signal, State, VecDeque, retry_after};

    /// RFC 9110, sections 5.6.7 and 10.2.3.
    #[test]
    fn a_collector_asks_for_seconds_or_for_a_date() {
        // 1994-11-06T08:49:37Z
        let now = 784_111_777;
        for (value, now, seconds) in [
            ("120", now, Some(120)),
            (" 0 ", now, Some(0)),
            ("Sun, 06 Nov 1994 08:49:37 GMT", now - 8, Some(8)),
            ("Sun, 06 Nov 1994 08:49:37 GMT", now + 8, Some(0)),
            ("Sun, 06 Nov 1994 08:49:37 CET", now, None),
            ("Sun, 31 Feb 1994 08:49:37 GMT", now, None),
            ("soon", now, None),
            ("-1", now, None),
            ("", now, None),
        ] {
            let want = seconds.map(Duration::from_secs);
            assert_eq!(retry_after(value, now), want, "{value:?}");
        }
    }

    fn record(size: usize) -> Record {
        Record {
            time: 0,
            severity: Severity::Info,
            body: "x".repeat(size),
            attrs: Vec::new(),
            span: [0; 8],
        }
    }

    /// Large outputs of processes do not fill the memory, and a batch of them
    /// is not too large for a collector.
    #[test]
    fn what_waits_is_limited_in_bytes_too() {
        let mut state = State {
            items: VecDeque::new(),
            bytes: 0,
            until: None,
            ended: false,
            flying: 0,
            flying_bytes: 0,
            lost: 0,
            reason: None,
        };
        let mib = 1024 * 1024;
        // One that is larger than everything has room in an empty lane.
        assert!(state.room(2 * KEPT_BYTES));
        for _ in 0..KEPT_BYTES / mib {
            assert!(state.room(mib));
            state.items.push_back(record(mib));
            state.bytes += mib;
        }
        assert!(!state.room(1) && state.full());
        let batch = state.batch();
        assert_eq!(batch.len(), BATCH_BYTES / mib);
        assert_eq!(state.flying, 4);
        // What is on its way needs its memory.
        assert!(!state.room(1));
        state.flying_bytes = 0;
        assert!(state.room(mib));

        let sizes = |state: &mut State<Record>, items: &[usize]| {
            state.items = items.iter().map(|size| record(*size)).collect();
            state.bytes = state.items.iter().map(Signal::size).sum();
            state.batch().len()
        };
        assert_eq!(sizes(&mut state, &[BATCH_BYTES + 1, 1]), 1);
        assert_eq!(sizes(&mut state, &[1, BATCH_BYTES, 1]), 1);
        assert_eq!(sizes(&mut state, &[0; 2 * BATCH]), BATCH);
        assert_eq!(state.items.len(), BATCH);
    }
}

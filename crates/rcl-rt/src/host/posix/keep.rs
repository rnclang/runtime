//! A call whose program outlives the connection (sessions.md, section 5.4):
//! what `keep.sh` and `attach.sh` say, and the word that lets them go.
//!
//! The program runs below the shell of the call. Its outputs go through
//! `tee` into two files of a directory of the call, and on to the channel.
//! Behind each of them the shell says how the program ended, with the mark
//! of the call, and waits for a word of the runtime. Then it removes the
//! directory. If the connection ends first, another call asks for the
//! directory, says how many bytes the runtime has, and gets the rest.

use std::io::Read;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::call::mark;
use crate::host::{Exit, Fate, Keep, Kept, Stream};
use crate::message::Message;

/// How long a call waits until its word is on its way. It is written at
/// once unless the connection hangs, and then the directory stays for a
/// while.
const SAID: Duration = Duration::from_secs(2);

/// The word that says that the runtime has everything.
const OK: &[u8] = b"ok\n";

/// Where the outputs of a kept process go: a directory that every machine
/// has, and one that Linux keeps in memory. `TMPDIR` can be another one in
/// each login.
fn place(keep: &Keep) -> &'static str {
    if keep.private { "/dev/shm" } else { "/tmp" }
}

/// The time since a fixed moment. Unlike [`std::time::Instant`], it counts
/// the time that the computer sleeps.
fn now() -> Option<Duration> {
    #[cfg(target_os = "linux")]
    const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
    #[cfg(not(target_os = "linux"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC_RAW;
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a timespec that the call may write.
    if unsafe { libc::clock_gettime(CLOCK, &raw mut time) } != 0 {
        return None;
    }
    let secs = u64::try_from(time.tv_sec).ok()?;
    Some(Duration::new(secs, u32::try_from(time.tv_nsec).ok()?))
}

/// Whether a missing directory proves that the program of `kept` did not
/// start. A machine keeps the directory for a while after the program has
/// ended. After that time the program can have run, also if nobody heard of
/// its start: a laptop can sleep for hours.
pub(super) fn never_started(kept: &Kept, system: &str) -> bool {
    let age = now()
        .zip(kept.sent)
        .and_then(|(now, sent)| now.checked_sub(sent));
    !kept.started
        && !system.is_empty()
        && system == kept.system
        // The machine counts whole seconds.
        && age.is_some_and(|age| age.as_secs() < kept.hold.as_secs())
}

/// A new directory for a call on a machine whose system said `system`.
pub(super) fn begin(keep: &Keep, system: String, name: Message) -> Kept {
    let id = mark();
    let id = id.trim_start_matches("rclmark-");
    Kept {
        dir: format!("{}/rcl-{id}", place(keep)),
        token: mark(),
        system,
        hold: keep.hold,
        sent: now(),
        name,
        ..Kept::default()
    }
}

/// How a shell said that its program ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Told {
    Exit(Exit),
    /// The program is not there any longer, and left no exit code.
    Gone,
    /// The machine could not keep all of its output.
    Short,
}

impl Told {
    fn parse(line: &[u8]) -> Told {
        let line = String::from_utf8_lossy(line);
        let mut words = line.split_whitespace();
        let how = words.next();
        let number = words.next().and_then(|n| n.parse().ok());
        match (how, number) {
            (Some("code"), Some(n)) => Told::Exit(Exit::Code(n)),
            (Some("signal"), Some(n)) => Told::Exit(Exit::Signal(n)),
            (Some("short"), _) => Told::Short,
            _ => Told::Gone,
        }
    }

    pub(super) fn fate(self) -> Fate {
        match self {
            Told::Exit(_) => Fate::Ended,
            Told::Gone => Fate::Gone,
            Told::Short => Fate::Short,
        }
    }
}

/// What `attach.sh` found.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) enum State {
    /// Nothing, and now the program cannot start any more. The text is that
    /// of the system.
    Absent(String),
    /// Nothing that belongs to the call.
    Lost,
    /// The program that runs below the shell with this process id.
    Runs(u32),
    /// The end of the program.
    Ended,
}

impl State {
    /// The state in the lines `body`, if the shell gave it.
    pub(super) fn parse(body: &[u8], mark: &str) -> Option<State> {
        let text = String::from_utf8_lossy(body);
        let line = text
            .split_inclusive('\n')
            .filter_map(|l| l.strip_suffix('\n'))
            .find_map(|l| l.strip_prefix(mark)?.strip_prefix(" state "))?;
        let mut words = line.split(' ');
        Some(match (words.next(), words.next(), words.next()) {
            (Some("absent"), system, _) => State::Absent(system.unwrap_or_default().to_owned()),
            (Some("held"), Some(pid), Some("runs")) => pid.parse().map_or(State::Lost, State::Runs),
            (Some("held"), _, Some("ended")) => State::Ended,
            _ => State::Lost,
        })
    }
}

/// The end of one output of a kept program: it takes the line of the shell
/// out of what the program printed.
#[derive(Default)]
struct Tail {
    /// The last bytes, if they can be the start of the line. No program
    /// knows the mark, but a piece can end in the middle of it.
    held: Vec<u8>,
    /// The line, once its start came.
    line: Option<Vec<u8>>,
    told: Option<Told>,
}

impl Tail {
    /// Takes a piece of the output and gives what the program printed.
    fn take(&mut self, start: &[u8], bytes: &[u8]) -> Vec<u8> {
        if let Some(line) = &mut self.line {
            if self.told.is_none() {
                line.extend_from_slice(bytes);
                if let Some(end) = line.iter().position(|b| *b == b'\n') {
                    self.told = Some(Told::parse(&line[..end]));
                }
            }
            return Vec::new();
        }
        let mut all = std::mem::take(&mut self.held);
        all.extend_from_slice(bytes);
        let mut from = 0;
        while let Some(next) = all[from..].iter().position(|b| *b == start[0]) {
            let at = from + next;
            let there = all.len() - at;
            if there >= start.len() {
                if all[at..].starts_with(start) {
                    let rest = all.split_off(at);
                    self.line = Some(Vec::new());
                    self.take(start, &rest[start.len()..]);
                    return all;
                }
            } else if start.starts_with(&all[at..]) {
                self.held = all.split_off(at);
                return all;
            }
            from = at + 1;
        }
        all
    }

    /// What was held back of an output that ended without the line. The
    /// program printed it, unless a part of the mark is there that no program
    /// knows.
    fn rest(&mut self) -> Vec<u8> {
        let mut held = std::mem::take(&mut self.held);
        if held.len() > super::call::MARK.len() {
            held.clear();
        }
        held
    }
}

/// What a call knows about its kept program.
pub(super) struct Keeping {
    pub(super) kept: Kept,
    /// The start of the line behind each output.
    start: Vec<u8>,
    out: Tail,
    err: Tail,
    /// The input of the shell.
    word: Word,
}

impl Keeping {
    /// `mark` is that of the call.
    pub(super) fn new(kept: Kept, mark: &str, word: Word) -> Keeping {
        Keeping {
            kept,
            start: format!("{mark} end ").into_bytes(),
            out: Tail::default(),
            err: Tail::default(),
            word,
        }
    }

    /// Takes a piece that came after `go` and gives what the program
    /// printed.
    pub(super) fn take(&mut self, stream: Stream, bytes: &[u8]) -> Vec<u8> {
        let tail = match stream {
            Stream::Stdout => &mut self.out,
            Stream::Stderr => &mut self.err,
        };
        tail.take(&self.start, bytes)
    }

    /// See [`Tail::rest`].
    pub(super) fn rest(&mut self, stream: Stream) -> Vec<u8> {
        match stream {
            Stream::Stdout => self.out.rest(),
            Stream::Stderr => self.err.rest(),
        }
    }

    /// How the program ended, once both outputs are complete.
    pub(super) fn told(&self) -> Option<Told> {
        self.out.told.and(self.err.told)
    }

    /// Lets the shell remove the directory.
    pub(super) fn release(&self) {
        self.word.say();
    }
}

impl Drop for Keeping {
    fn drop(&mut self) {
        self.word.close();
    }
}

#[derive(Default)]
struct Word_ {
    said: bool,
    sent: bool,
    closed: bool,
}

/// The input of the shell of a kept call: nothing until the runtime has
/// everything, and then one word. Without the word it ends with the call.
#[derive(Clone, Default)]
pub(super) struct Word(Arc<(Mutex<Word_>, Condvar)>);

impl Word {
    fn state(&self) -> MutexGuard<'_, Word_> {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The input for the shell.
    pub(super) fn input(&self) -> Listen {
        Listen {
            word: self.clone(),
            at: 0,
        }
    }

    /// Says the word, and waits until the transport took it: the connection
    /// can be closed right after the call.
    fn say(&self) {
        let mut state = self.state();
        state.said = true;
        self.0.1.notify_all();
        drop(
            self.0
                .1
                .wait_timeout_while(state, SAID, |s| !s.sent)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }

    fn close(&self) {
        self.state().closed = true;
        self.0.1.notify_all();
    }
}

/// The reader of a [`Word`], for the thread that copies the input.
pub(super) struct Listen {
    word: Word,
    at: usize,
}

impl Read for Listen {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let state = self.word.state();
        let mut state = self
            .word
            .0
            .1
            .wait_while(state, |s| !s.said && !s.closed)
            .unwrap_or_else(PoisonError::into_inner);
        if !state.said || self.at == OK.len() {
            // Whoever reads again has written what it got before.
            state.sent = true;
            self.word.0.1.notify_all();
            return Ok(0);
        }
        let n = buf.len().min(OK.len() - self.at);
        buf[..n].copy_from_slice(&OK[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

impl Drop for Listen {
    /// The transport stopped to read: nobody waits for it.
    fn drop(&mut self) {
        self.word.state().sent = true;
        self.word.0.1.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &[u8] = b"rclmark-0123 end ";

    fn split(text: &[u8], size: usize) -> (Vec<u8>, Option<Told>) {
        let mut tail = Tail::default();
        let mut out = Vec::new();
        for piece in text.chunks(size) {
            out.extend(tail.take(START, piece));
        }
        (out, tail.told)
    }

    #[test]
    fn the_start_of_the_line_is_no_output_either() {
        let rows: [(&[u8], &[u8]); 4] = [
            (b"for the server", b"r"),
            (b"rclmark-", b"rclmark-"),
            (b"ok\nrclmark-0", b""),
            (b"ok\nrclmark-0123 end", b""),
        ];
        for (text, rest) in rows {
            let mut tail = Tail::default();
            tail.take(START, text);
            assert_eq!(tail.rest(), rest, "{}", text.escape_ascii());
        }
    }

    #[test]
    fn the_line_of_the_shell_is_no_output() {
        let rows: [(&[u8], &[u8], Option<Told>); 6] = [
            (b"one\ntwo", b"one\ntwo", None),
            (
                b"one\ntworclmark-0123 end code 5\n",
                b"one\ntwo",
                Some(Told::Exit(Exit::Code(5))),
            ),
            (
                b"rclmark-0123 end signal 9\n",
                b"",
                Some(Told::Exit(Exit::Signal(9))),
            ),
            (
                b"rrclmark-rclmark-0123 enrclmark-0123 end short\n",
                b"rrclmark-rclmark-0123 en",
                Some(Told::Short),
            ),
            (b"rclmark-0123 end gone\n", b"", Some(Told::Gone)),
            // The connection ended in the middle of the line. What was held
            // back does not count, and the next call sends it again.
            (b"onerclmark-01", b"one", None),
        ];
        for (text, out, told) in rows {
            for size in 1..=text.len() {
                let name = format!("{:?} by {size}", String::from_utf8_lossy(text));
                assert_eq!(split(text, size), (out.to_vec(), told), "{name}");
            }
        }
    }

    #[test]
    fn the_word_ends_the_input() {
        let word = Word::default();
        let mut input = word.input();
        let reader = std::thread::spawn(move || {
            let mut all = Vec::new();
            input.read_to_end(&mut all).unwrap();
            all
        });
        word.say();
        assert_eq!(reader.join().unwrap(), b"ok\n");

        let word = Word::default();
        let mut input = word.input();
        word.close();
        assert_eq!(input.read(&mut [0; 8]).unwrap(), 0);
    }

    #[test]
    fn states() {
        let rows = [
            (
                "m state absent abc.1\n",
                Some(State::Absent("abc.1".into())),
            ),
            ("m state absent \n", Some(State::Absent(String::new()))),
            ("m state nowhere\n", Some(State::Lost)),
            ("m state strange\n", Some(State::Lost)),
            ("m state held 42 runs\n", Some(State::Runs(42))),
            ("m state held 42 ended\n", Some(State::Ended)),
            ("m state held 42 ru", None),
            ("", None),
        ];
        for (text, want) in rows {
            assert_eq!(State::parse(text.as_bytes(), "m"), want, "{text:?}");
        }
    }
}

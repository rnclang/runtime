//! Calls on files that the engine can stop waiting for (design/runtime.md,
//! section 4.2).
//!
//! Nothing can end a system call that waits for a file system that stopped
//! answering. So another thread makes the calls on files, the helper
//! ([`helper`](super::helper)), and the calling thread waits for them and
//! looks at the limits. When a limit passes, the helper
//! takes no further step ([`Caller::check`]), and it gets [`LINGER`] to say
//! how far it got. If it does not, it is in the kernel, and the call fails
//! without it.
//!
//! What needs the limits or borrows from the caller stays on the calling
//! thread. The helper asks for it: a piece of the content, and the command
//! of `validate` ([`Ask`]).

use std::collections::VecDeque;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::helper::aside;
use super::line::{Missed, Receiver, Sender, line};
use super::{POLL, files};
use crate::clock::Watch;
use crate::diag::Code;
use crate::host::{Failure, Progress};
use crate::message::{Message, public, subject};
use crate::say;

/// The size of the pieces in which content moves.
pub(super) const PIECE: usize = 64 * 1024;

/// How long a call may take to end after its limits have passed. One that
/// takes longer waits for the system.
const LINGER: Duration = Duration::from_secs(1);

/// The content of a piece: how many bytes of the buffer it has, 0 at the
/// end of the content.
pub(super) type Piece = (Vec<u8>, io::Result<usize>);

/// What the helper asks the calling thread for. It waits for the answer.
pub(super) enum Ask {
    /// The next piece of the content, in this buffer.
    Piece(Vec<u8>, Sender<Piece>),
    /// The command of `validate` for the new file at this path.
    Validate(PathBuf, Sender<Result<(), Failure>>),
}

/// Why the call has to end, once its limits have passed.
#[derive(Default)]
struct Stopped(Mutex<Option<Code>>);

impl Stopped {
    fn get(&self) -> Option<Code> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, code: Code) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(code);
    }
}

/// The calling thread, as the helper sees it. The call is over when it is
/// dropped.
pub(super) struct Caller {
    asks: Sender<Ask>,
    stopped: Arc<Stopped>,
}

impl Caller {
    /// Fails if the limits of the call have passed. A call checks this
    /// before each step that changes something, so that a step that hung
    /// is the last one, however late it returns.
    pub(super) fn check(&self) -> Result<(), Failure> {
        match self.stopped.get() {
            Some(code) => Err(Failure::ended(code).before_change()),
            None => Ok(()),
        }
    }

    /// Asks for something. Nothing comes if the calling thread is gone.
    fn ask<T>(&self, ask: impl FnOnce(Sender<T>) -> Ask) -> Receiver<T> {
        let (to, answer) = line();
        self.asks.send(ask(to));
        answer
    }

    /// Lets the calling thread run the command of `validate` for the new
    /// file at `path`.
    pub(super) fn validate(&self, path: &Path) -> Result<(), Failure> {
        let answer = self.ask(|to| Ask::Validate(path.to_owned(), to));
        answer.receive().unwrap_or_else(|| self.check())
    }

    /// Asks for the pieces of the content.
    pub(super) fn pieces(&self) -> Asked<'_> {
        let mut asked = Asked {
            caller: self,
            answers: VecDeque::new(),
        };
        // The calling thread gets a piece while the helper writes another.
        asked.again(vec![0; PIECE]);
        asked.again(vec![0; PIECE]);
        asked
    }
}

/// The pieces of the content that the helper asked for, in their order.
pub(super) struct Asked<'a> {
    caller: &'a Caller,
    answers: VecDeque<Receiver<Piece>>,
}

impl Asked<'_> {
    /// Asks for one more piece, in a buffer that is free.
    pub(super) fn again(&mut self, buf: Vec<u8>) {
        self.answers
            .push_back(self.caller.ask(|to| Ask::Piece(buf, to)));
    }

    /// The next piece, or `None` if the calling thread is gone.
    pub(super) fn next(&mut self) -> Option<Piece> {
        self.answers.pop_front()?.receive()
    }
}

/// The call of a machine that a helper makes.
type Work = Box<dyn FnOnce(Caller) + Send>;

/// Lets a helper do `work`, answers what it asks, and returns when it
/// dropped its [`Caller`]. Fails when it does not after the limits of
/// `watch` have passed. `what` names the call.
fn wait(
    what: &dyn Fn() -> Message,
    watch: &Watch<'_>,
    answer: &mut dyn FnMut(Ask),
    work: Work,
) -> Result<(), Failure> {
    if let Some(code) = watch.stop() {
        return Err(Failure::ended(code).before_change());
    }
    let (to, asks) = line();
    let stopped = Arc::new(Stopped::default());
    let caller = Caller {
        asks: to,
        stopped: Arc::clone(&stopped),
    };
    aside(watch.clock, Box::new(move || work(caller)));
    let mut since = None;
    loop {
        let left = match since {
            None => watch.remaining().map_or(POLL, |n| {
                POLL.min(Duration::from_nanos(u64::try_from(n).unwrap_or(0)))
            }),
            Some(since) => LINGER.saturating_sub(Instant::elapsed(&since)),
        };
        match asks.receive_in(left) {
            Ok(ask) => answer(ask),
            // The call did its work, whatever the limits say now.
            Err(Missed::Over) => return Ok(()),
            Err(Missed::Late) => {
                if let Some(code) = stopped.get().filter(|_| left.is_zero()) {
                    return Err(in_the_kernel(what(), code));
                }
            }
        }
        if since.is_none()
            && let Some(code) = watch.stop()
        {
            stopped.set(code);
            since = Some(Instant::now());
        }
    }
}

/// The failure of a call that did not return after its limits had passed.
fn in_the_kernel(what: Message, code: Code) -> Failure {
    let why = if code == Code::CANCELED {
        "the run was canceled"
    } else {
        "the deadline passed"
    };
    Failure::new(
        code,
        Progress::Unknown,
        say!(
            "{}, and {} is still in the kernel, where nothing can end it: \
             it may finish later, for example when its file system answers again",
            public(why),
            what
        ),
    )
}

/// Lets a helper make `call`, and gives what it gives. `answer` answers
/// what it asks.
pub(super) fn call_with<T: Send + 'static>(
    what: &dyn Fn() -> Message,
    watch: &Watch<'_>,
    answer: &mut dyn FnMut(Ask),
    call: impl FnOnce(&Caller) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let made = Arc::new(Mutex::new(None));
    let to = Arc::clone(&made);
    let work = move |caller: Caller| {
        let result = call(&caller);
        put(&to, result);
        // Whoever has the last reference drops a result that comes too late.
        drop(to);
        drop(caller);
    };
    wait(what, watch, answer, Box::new(work))?;
    take(&made)
}

type Slot<T> = Mutex<Option<Result<T, Failure>>>;

fn put<T>(slot: &Slot<T>, result: Result<T, Failure>) {
    *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(result);
}

fn take<T>(slot: &Slot<T>) -> Result<T, Failure> {
    let result = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
    result.unwrap_or_else(|| {
        Err(Failure::new(
            Code::FILE_ERROR,
            Progress::Unknown,
            "the thread of the call ended without a result",
        ))
    })
}

/// Lets a helper make the call `call` on the file at `path`, which it gets.
pub(super) fn call<T: Send + 'static>(
    path: &str,
    watch: &Watch<'_>,
    call: impl FnOnce(&str, &Caller) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let owned = path.to_owned();
    call_with(&|| on(path), watch, &mut |_| {}, move |caller| {
        call(&owned, caller)
    })
}

/// The name of a call on the file at `path`.
pub(super) fn on(path: &str) -> Message {
    say!("the call on {}", subject(path))
}

/// Opens a regular file on a helper, which then reads it ahead, piece by
/// piece. Says how many bytes the file has.
pub(super) fn open(path: &str, watch: &Watch<'_>) -> Result<(u64, Pieces), Failure> {
    let made = Arc::new(Mutex::new(None));
    let (to, from) = line();
    let work = {
        let (made, path) = (Arc::clone(&made), path.to_owned());
        move |caller: Caller| {
            let file = match files::open(&path) {
                Ok((size, file)) => {
                    put(&made, Ok(size));
                    Some((size, file))
                }
                Err(failure) => {
                    put(&made, Err(failure));
                    None
                }
            };
            drop(caller);
            if let Some((size, file)) = file {
                read_ahead(file, size, &to);
            }
        }
    };
    wait(&|| on(path), watch, &mut |_| {}, Box::new(work)).map_err(Failure::before_change)?;
    let size = take(&made)?;
    Ok((
        size,
        Pieces {
            from,
            piece: Vec::new(),
            at: 0,
            over: false,
        },
    ))
}

/// Reads `file` to its end, or until nobody takes the pieces.
fn read_ahead(mut file: std::fs::File, size: u64, to: &Sender<io::Result<Vec<u8>>>) {
    // One byte more than a small file has, so that it is one piece. The
    // files of some systems say that they are empty.
    let room = usize::try_from(size + 1).map_or(PIECE, |n| n.clamp(4096, PIECE));
    loop {
        let mut piece = vec![0; room];
        let read = file.read(&mut piece).map(|n| {
            piece.truncate(n);
            piece
        });
        let last = !read.as_ref().is_ok_and(|piece| !piece.is_empty());
        if !to.send_next(read) || last {
            return;
        }
    }
}

/// The reader of a file that a helper reads ahead. It fails with
/// `WouldBlock` when the helper needs more than a moment.
pub(super) struct Pieces {
    from: Receiver<io::Result<Vec<u8>>>,
    piece: Vec<u8>,
    at: usize,
    over: bool,
}

impl Read for Pieces {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at == self.piece.len() && !self.over && !buf.is_empty() {
            let read = self.from.receive_in(POLL).map_err(|missed| match missed {
                Missed::Late => io::ErrorKind::WouldBlock.into(),
                Missed::Over => io::Error::other(Message::from("the thread that reads ended")),
            })?;
            self.over = !read.as_ref().is_ok_and(|piece| !piece.is_empty());
            (self.piece, self.at) = (read?, 0);
        }
        let n = buf.len().min(self.piece.len() - self.at);
        buf[..n].copy_from_slice(&self.piece[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// The reader of the file at `path` within the limits of `watch`.
pub(super) struct Within<'w> {
    pub from: Pieces,
    pub path: String,
    pub watch: Watch<'w>,
}

impl Read for Within<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut waited = false;
        loop {
            if let Some(code) = self.watch.stop() {
                let failure = if waited {
                    in_the_kernel(on(&self.path), code)
                } else {
                    Failure::ended(code)
                };
                return Err(failure.before_change().into());
            }
            match self.from.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => waited = true,
                read => return read,
            }
        }
    }
}

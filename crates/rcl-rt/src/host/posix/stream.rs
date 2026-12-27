//! The content of a file from a source (network.md, section 10.4).
//!
//! The size of a stream is not known before its end, and a script cannot
//! tell the end of the content from a connection that broke. So the
//! content first goes into a new file next to the target, with a call of
//! its own that ends by saying how many bytes it got. Only if these are
//! all, the call that writes a file takes the new one.
//!
//! The calling thread reads the source, because it can be borrowed, and
//! gives the pieces to the transport through a short queue. So a slow
//! machine slows the source down, and nothing piles up between them.

use std::io::{self, Read};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::Duration;

use super::call::{Call, GONE, Grace, Kind};
use super::{Posix, Script, about, empty, no_nul, operand, text, unreadable};
use crate::clock::Watch;
use crate::diag::Code;
use crate::host::{Failure, Machine, Progress, Removal, Source};
use crate::message::{public, subject};
use crate::say;

const RECEIVE: &str = super::RECEIVE;
const SAME: &str = super::SAME;

/// The size of the pieces that are read from a source.
const PIECE: usize = 64 * 1024;

/// How many pieces wait for the transport.
const QUEUE: usize = 16;

/// How long a wait for room in the queue is, before the limits are looked
/// at again.
const WAIT: Duration = Duration::from_millis(2);

/// A new file next to its target, with the whole content.
pub(super) struct Received {
    pub(super) path: String,
    pub(super) size: u64,
}

impl Received {
    fn parse(out: &[u8]) -> Option<Received> {
        let nul = out.iter().position(|b| *b == 0)?;
        let size = std::str::from_utf8(&out[nul + 1..]).ok()?;
        Some(Received {
            path: String::from_utf8(out[..nul].to_vec()).ok()?,
            size: size.strip_suffix('\n')?.parse().ok()?,
        })
    }
}

/// The input of a call that another thread fills. It ends when that thread
/// drops its end.
struct Pieces {
    from: Receiver<Vec<u8>>,
    piece: Vec<u8>,
    pos: usize,
}

impl Read for Pieces {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.pos == self.piece.len() {
            let Ok(piece) = self.from.recv() else {
                return Ok(0);
            };
            self.piece = piece;
            self.pos = 0;
        }
        let n = buf.len().min(self.piece.len() - self.pos);
        buf[..n].copy_from_slice(&self.piece[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

impl Posix {
    /// Puts the content of `source` into a new file next to `target`. The
    /// target stays as it is.
    pub(super) fn receive(
        &self,
        target: &str,
        source: Source<'_>,
        watch: &Watch<'_>,
    ) -> Result<Received, Failure> {
        let mut script = Script::new();
        script.var("rcl_p", target);
        let mut reader = match source {
            Source::Reader(reader) => reader,
            Source::File(path) => {
                no_nul(&path)?;
                script.var("rcl_from", &operand(&path));
                let done = self
                    .run(RECEIVE, script, empty(), watch)
                    .map_err(|f| about(f, target))?;
                return Received::parse(&done.stdout).ok_or_else(|| unreadable(target));
            }
        };
        let (to, from) = sync_channel(QUEUE);
        let mut call = Call::start(
            &*self.transport,
            &script.finish(RECEIVE),
            Box::new(Pieces {
                from,
                piece: Vec::new(),
                pos: 0,
            }),
            Kind::Plain,
            watch,
        )?;
        let sent = match self.send(&mut call, &mut *reader, to, watch) {
            Ok(sent) => sent,
            Err(mut failure) => {
                // The end of the input can reach the script before the
                // signal does: it then reports the part as a whole.
                if let Some(part) = Received::parse(call.printed()) {
                    failure.untouched &= self.discard(&part);
                }
                return Err(failure);
            }
        };
        let done = call
            .finish(&*self.transport, watch)
            .map_err(|f| about(f, target))?;
        let new = Received::parse(&done.stdout).ok_or_else(|| unreadable(target))?;
        if new.size != sent {
            self.discard(&new);
            return Err(Failure::new(
                Code::FILE_ERROR,
                Progress::Completed,
                say!(
                    "{} did not get its whole content: {} of {} bytes arrived",
                    subject(target),
                    new.size,
                    sent
                ),
            ));
        }
        Ok(new)
    }

    /// Copies `source` to the call until the end of either, and gives the
    /// number of bytes. A source that fails and a limit that passes end the
    /// call; the failure says whether that removed the new file.
    fn send(
        &self,
        call: &mut Call,
        source: &mut dyn Read,
        to: SyncSender<Vec<u8>>,
        watch: &Watch<'_>,
    ) -> Result<u64, Failure> {
        let mut buf = vec![0; PIECE];
        let mut waiting = None;
        let mut sent = 0;
        while !call.ended() {
            if let Some(code) = watch.stop() {
                call.end(&*self.transport, to, &mut |_, _| {});
                let why = if code == Code::CANCELED {
                    "the run was canceled"
                } else {
                    "the deadline passed"
                };
                let failure = Failure::new(
                    code,
                    Progress::Unknown,
                    say!(
                        "{} before the whole content arrived; the target is unchanged",
                        public(why)
                    ),
                );
                return Err(Failure {
                    untouched: call.cleaned(),
                    ..failure
                });
            }
            let piece = match waiting.take() {
                Some(piece) => piece,
                None => match source.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        sent += n as u64;
                        buf[..n].to_vec()
                    }
                    // A source that has to wait: look at the limits and ask
                    // again.
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                        ) =>
                    {
                        call.poll(Duration::ZERO);
                        continue;
                    }
                    Err(e) => {
                        call.end(&*self.transport, to, &mut |_, _| {});
                        return Err(Failure {
                            untouched: call.cleaned(),
                            ..Failure::of_content(e)
                        });
                    }
                },
            };
            match to.try_send(piece) {
                Ok(()) => call.poll(Duration::ZERO),
                Err(TrySendError::Full(piece)) => {
                    waiting = Some(piece);
                    call.poll(WAIT);
                }
                // The transport stopped reading: the call ended, or the
                // connection. The call says which.
                Err(TrySendError::Disconnected(_)) => break,
            }
        }
        Ok(sent)
    }

    /// Whether the file at `target` has the content of `new`.
    pub(super) fn same(
        &self,
        new: &Received,
        target: &str,
        watch: &Watch<'_>,
    ) -> Result<bool, Failure> {
        let mut script = Script::new();
        script.var("rcl_new", &new.path);
        script.var("rcl_p", target);
        let done = self
            .run(SAME, script, empty(), watch)
            .map_err(|f| about(f, target))?;
        match text(&done.stdout).as_str() {
            "same\n" => Ok(true),
            "differ\n" => Ok(false),
            "unknown\n" => {
                let (new, old) = (self.read(&new.path, watch)?, self.read(target, watch)?);
                equal(new, old, watch)
            }
            _ => Err(unreadable(target)),
        }
    }

    /// Removes a new file that did not take the place of its target. The
    /// limits of the call can have passed, so this has [`GONE`] of its own.
    /// If it fails, for example because the connection is lost, the file
    /// stays: the failure that led here is the one to report. Gives whether
    /// the file is gone.
    pub(super) fn discard(&self, new: &Received) -> bool {
        let grace = Grace::new(GONE);
        self.remove(&new.path, Removal::File, &grace.watch())
            .is_ok()
    }
}

/// Whether two readers give the same bytes.
fn equal(a: impl Read, b: impl Read, watch: &Watch<'_>) -> Result<bool, Failure> {
    use std::io::BufRead;
    let mut a = io::BufReader::with_capacity(PIECE, a);
    let mut b = io::BufReader::with_capacity(PIECE, b);
    loop {
        if let Some(code) = watch.stop() {
            return Err(Failure::new(
                code,
                Progress::Unknown,
                "the call was ended while it compared the content; the target is unchanged",
            ));
        }
        let n = {
            let left = a.fill_buf().map_err(Failure::of_content)?;
            let right = b.fill_buf().map_err(Failure::of_content)?;
            let n = left.len().min(right.len());
            if n == 0 {
                return Ok(left.is_empty() && right.is_empty());
            }
            if left[..n] != right[..n] {
                return Ok(false);
            }
            n
        };
        a.consume(n);
        b.consume(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::SystemClock;

    #[test]
    fn two_readers_are_equal_whatever_their_pieces_are() {
        let clock = SystemClock::new();
        let watch = Watch {
            clock: &clock,
            deadline: None,
        };
        let long = vec![7; 3 * PIECE + 1];
        let mut other = long.clone();
        other[3 * PIECE] = 8;
        let split = |bytes: &[u8]| -> Box<dyn Read + Send> {
            let (left, right) = bytes.split_at(bytes.len() / 3);
            Box::new(io::Cursor::new(left.to_vec()).chain(io::Cursor::new(right.to_vec())))
        };
        let whole =
            |bytes: &[u8]| -> Box<dyn Read + Send> { Box::new(io::Cursor::new(bytes.to_vec())) };
        for (a, b, want) in [
            (&long[..], &long[..], true),
            (&long, &other, false),
            (&long, &long[1..], false),
            (&[], &[], true),
            (&[], &[1], false),
        ] {
            assert_eq!(equal(split(a), whole(b), &watch).unwrap(), want);
            assert_eq!(equal(whole(b), split(a), &watch).unwrap(), want);
        }
    }

    #[test]
    fn the_report_of_a_new_file() {
        let new = Received::parse(b"/a\nb/.c.rcl.1\x0012\n").unwrap();
        assert_eq!((new.path.as_str(), new.size), ("/a\nb/.c.rcl.1", 12));
        for bad in [&b""[..], b"/a 12\n", b"/a\x00", b"/a\x0012", b"/a\x00-1\n"] {
            assert!(Received::parse(bad).is_none(), "{bad:?}");
        }
    }
}

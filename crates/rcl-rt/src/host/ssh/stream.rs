//! A TCP connection from the machine of a connection: one SSH channel of the
//! type `direct-tcpip` (design/runtime.md, section 6). The server resolves
//! the name and connects.
//!
//! An upload can write for a long time before it reads anything, so the
//! channel needs the queue of [`Held`] as much as that of a command.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use russh::client::Msg;
use russh::{ChannelMsg, ChannelOpenFailure, ChannelWriteHalf};
use tokio::io::{AsyncWrite, AsyncWriteExt};

use super::channel::{Held, lost};
use super::{Background, Connection};
use crate::clock::Watch;
use crate::diag::Code;
use crate::host::posix::POLL;
use crate::host::{self, Failure, Progress};
use crate::message::{Message, public};
use crate::say;

/// Opens a connection from the machine to `host` and `port` within `limit`.
pub(super) fn connect(
    through: &Connection,
    host: &str,
    port: u16,
    limit: Duration,
    watch: &Watch<'_>,
) -> Result<Box<dyn host::Connection>, Failure> {
    let machine = through.open.label.as_str();
    let failed = |code, why: Message| Failure::new(code, Progress::NotStarted, why);
    let to = Some((host.to_owned(), port));
    let channel = match through.open_channel(to, limit, &|| watch.stop())? {
        Some(Ok(channel)) => channel,
        Some(Err(russh::Error::ChannelOpenFailure(
            ChannelOpenFailure::AdministrativelyProhibited | ChannelOpenFailure::UnknownChannelType,
        ))) => {
            return Err(failed(
                Code::FORWARDING_REFUSED,
                say!(
                    "the machine {} does not allow forwarded connections",
                    public(machine)
                ),
            ));
        }
        Some(Err(russh::Error::ChannelOpenFailure(reason))) => {
            let why = match reason {
                ChannelOpenFailure::ConnectFailed => {
                    say!("the machine {} cannot connect to it", public(machine))
                }
                other => say!(
                    "the machine {} refused to connect to it: {}",
                    public(machine),
                    public(format_args!("{other:?}"))
                ),
            };
            return Err(failed(Code::SERVER_UNREACHABLE, why));
        }
        Some(Err(e)) => return Err(lost(machine, say!("{}", e))),
        None => {
            return Err(failed(
                Code::SERVER_UNREACHABLE,
                say!(
                    "no connection from the machine {} within {}",
                    public(machine),
                    public(format_args!("{limit:?}"))
                ),
            ));
        }
    };
    let (read, write) = channel.split();
    Ok(Box::new(Stream {
        background: Arc::clone(&through.open.background),
        held: Held::new(&through.open.background, read),
        writer: Box::new(write.make_writer()),
        write: Some(write),
        piece: Vec::new(),
        at: 0,
        done: false,
    }))
}

/// A connection that the machine opened.
struct Stream {
    background: Arc<Background>,
    held: Held,
    writer: Box<dyn AsyncWrite + Send + Unpin>,
    /// Closes the channel at the end.
    write: Option<ChannelWriteHalf<Msg>>,
    /// The data that came last, of which `at` bytes are read.
    piece: Vec<u8>,
    at: usize,
    /// Whether the server sent the end of its data.
    done: bool,
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let until = Instant::now() + POLL;
        loop {
            let rest = &self.piece[self.at..];
            if !rest.is_empty() || buf.is_empty() {
                let n = rest.len().min(buf.len());
                buf[..n].copy_from_slice(&rest[..n]);
                self.at += n;
                return Ok(n);
            }
            if self.done {
                return Ok(0);
            }
            match self.held.take(Some(until)) {
                None => return Err(io::ErrorKind::WouldBlock.into()),
                Some(Some(ChannelMsg::Data { data })) => {
                    self.piece = data.to_vec();
                    self.at = 0;
                }
                Some(Some(ChannelMsg::Eof | ChannelMsg::Close)) => self.done = true,
                Some(Some(_)) => {}
                Some(None) => {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionReset,
                        Message::from("the connection to the machine ended"),
                    ));
                }
            }
        }
    }
}

impl Write for Stream {
    /// The writer keeps a piece that it cannot send yet. The next call has
    /// the same bytes, and the writer then goes on with that piece.
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.held.closed() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                Message::from("the server closed the connection"),
            ));
        }
        let writer = &mut self.writer;
        self.background
            .handle
            .block_on(async { tokio::time::timeout(POLL, writer.write(buf)).await })
            .unwrap_or_else(|_| Err(io::ErrorKind::WouldBlock.into()))
    }

    /// What was written is with the connection already.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.held.close();
        if let Some(write) = self.write.take() {
            self.background.handle.spawn(async move {
                let _ = write.close().await;
            });
        }
    }
}

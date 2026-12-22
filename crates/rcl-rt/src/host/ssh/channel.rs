//! A command on the machine of a connection: one SSH channel of the type
//! `session` with an `exec` request (design/runtime.md, section 4.4).
//!
//! The command of `posix` is a list of fixed texts. SSH takes one line,
//! which the login shell of the user reads, so each element goes into
//! single quotes. The bootstrap of `posix` holds no single quote, no `!`
//! and no line feed, so the line means the same to every login shell.
//!
//! The thread that called [`Connection::start`] reads the messages of the
//! channel itself, so a slow reader holds the data back on the machine
//! instead of in memory. A thread of its own copies the input in pieces of
//! 64 KiB and then sends the end of the input.

use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::io::Read;
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::thread;
use std::time::{Duration, Instant};

use russh::client::Msg;
use russh::{ChannelMsg, ChannelOpenFailure, ChannelReadHalf, ChannelWriteHalf, Sig};
use tokio::io::AsyncWriteExt;

use super::{Background, Connection};
use crate::diag::Code;
use crate::host::posix::{Channel, Event, Input, Transport};
use crate::host::{Exit, Failure, Progress, Stream};

/// The size of the pieces of the input.
const PIECE: usize = 64 * 1024;

/// The first wait before the machine is asked again for a channel that it
/// refused because too many are open.
const FIRST_PAUSE: Duration = Duration::from_millis(50);

/// The longest wait between two such requests.
const LONGEST_PAUSE: Duration = Duration::from_secs(1);

/// The line that SSH sends for `command`: each element in single quotes.
pub(super) fn line(command: &[String]) -> String {
    let words: Vec<String> = command
        .iter()
        .map(|w| format!("'{}'", w.replace('\'', "'\\''")))
        .collect();
    words.join(" ")
}

/// The number of a signal that SSH names, on the kernel of the machine.
/// Only `USR1` and `USR2` differ between Linux and macOS among the names
/// that a server sends.
fn signal(name: &Sig, kernel: &str) -> i32 {
    let darwin = kernel == "Darwin";
    match name {
        Sig::HUP => 1,
        Sig::INT => 2,
        Sig::QUIT => 3,
        Sig::ILL => 4,
        Sig::ABRT => 6,
        Sig::FPE => 8,
        Sig::KILL => 9,
        Sig::SEGV => 11,
        Sig::PIPE => 13,
        Sig::ALRM => 14,
        Sig::TERM => 15,
        Sig::USR1 if darwin => 30,
        Sig::USR1 => 10,
        Sig::Custom(other) => match (other.as_str(), darwin) {
            ("TRAP", _) => 5,
            ("BUS", true) => 10,
            ("BUS", false) => 7,
            ("USR2", true) => 31,
            ("USR2", false) => 12,
            ("SYS", true) => 12,
            ("SYS", false) => 31,
            ("XCPU", _) => 24,
            ("XFSZ", _) => 25,
            _ => 0,
        },
    }
}

fn lost(machine: &str, why: &str) -> Failure {
    Failure::new(
        Code::CONNECTION_LOST,
        Progress::NotStarted,
        format!("the connection to the machine {machine} is lost: {why}"),
    )
}

impl Transport for Connection {
    fn start(&self, command: &[String], input: Input) -> Result<Box<dyn Channel>, Failure> {
        let open = &self.open;
        let machine = open.label.as_str();
        let runtime = &open.background.handle;
        let handle = open.handle();
        let until = Instant::now() + open.limit;
        let mut pause = FIRST_PAUSE;
        let channel = loop {
            let left = until.saturating_duration_since(Instant::now());
            let opened = runtime.block_on(async {
                tokio::time::timeout(left, handle.channel_open_session()).await
            });
            match opened {
                Ok(Ok(channel)) => break channel,
                // A server that has too many channels open refuses one
                // more: OpenSSH says "connect failed" for a session over
                // MaxSessions, other servers say "resource shortage" or
                // "administratively prohibited".
                Ok(Err(russh::Error::ChannelOpenFailure(
                    ChannelOpenFailure::ConnectFailed
                    | ChannelOpenFailure::AdministrativelyProhibited
                    | ChannelOpenFailure::ResourceShortage,
                ))) if Instant::now() + pause < until => {
                    thread::sleep(pause);
                    pause = (pause * 2).min(LONGEST_PAUSE);
                }
                Ok(Err(russh::Error::ChannelOpenFailure(reason))) => {
                    return Err(Failure::new(
                        Code::START_FAILED,
                        Progress::NotStarted,
                        format!("the machine {machine} refused to open a channel: {reason:?}"),
                    ));
                }
                Ok(Err(e)) => return Err(lost(machine, &e.to_string())),
                Err(_) => {
                    return Err(lost(
                        machine,
                        &format!(
                            "it did not open a channel within {}s",
                            open.limit.as_secs_f64()
                        ),
                    ));
                }
            }
        };
        let (mut read, write) = channel.split();
        let mut early = VecDeque::new();
        let left = until.saturating_duration_since(Instant::now());
        let answered = runtime.block_on(async {
            tokio::time::timeout(left, async {
                write
                    .exec(true, line(command))
                    .await
                    .map_err(|e| lost(machine, &e.to_string()))?;
                // The answer to the request comes before the output of the
                // command; anything else is kept for the reader.
                loop {
                    match read.wait().await {
                        Some(ChannelMsg::Success) => return Ok(()),
                        Some(ChannelMsg::Failure) => {
                            return Err(Failure::new(
                                Code::START_FAILED,
                                Progress::NotStarted,
                                format!("the machine {machine} refused to run a command"),
                            ));
                        }
                        Some(ChannelMsg::Close) => {
                            early.push_back(ChannelMsg::Close);
                            return Ok(());
                        }
                        Some(msg) => early.push_back(msg),
                        None => return Err(lost(machine, "the channel ended")),
                    }
                }
            })
            .await
        });
        match answered {
            Ok(Ok(())) => {}
            Ok(Err(failure)) => return Err(failure),
            Err(_) => {
                return Err(lost(
                    machine,
                    &format!(
                        "it did not answer a request within {}s",
                        open.limit.as_secs_f64()
                    ),
                ));
            }
        }
        let (stop, stopped) = tokio::sync::watch::channel(());
        let writer = write.make_writer();
        let feeder = Arc::clone(&open.background);
        thread::spawn(move || feed(&feeder.handle, writer, input, stopped));
        Ok(Box::new(SshChannel {
            background: Arc::clone(&open.background),
            read: Some(read),
            write: Some(write),
            early,
            exit: None,
            done: false,
            stop: Some(stop),
            kernel: open.kernel.clone(),
        }))
    }
}

/// Copies `input` to the channel and then sends the end of the input. It
/// stops when the channel is done: `stopped` then changes.
fn feed(
    runtime: &tokio::runtime::Handle,
    mut writer: impl tokio::io::AsyncWrite + Unpin,
    mut input: Input,
    mut stopped: tokio::sync::watch::Receiver<()>,
) {
    let mut buf = vec![0; PIECE];
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let sent = runtime.block_on(first(writer.write_all(&buf[..n]), stopped.changed()));
        if !matches!(sent, Some(Ok(()))) {
            return;
        }
    }
    let _ = runtime.block_on(first(writer.shutdown(), stopped.changed()));
}

/// The output of `work`, or `None` if `stop` ends first.
async fn first<T>(work: impl Future<Output = T>, stop: impl Future) -> Option<T> {
    let mut work = pin!(work);
    let mut stop = pin!(stop);
    poll_fn(|cx| {
        if let Poll::Ready(out) = work.as_mut().poll(cx) {
            return Poll::Ready(Some(out));
        }
        if stop.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        Poll::Pending
    })
    .await
}

/// A command that runs on the machine of a connection.
struct SshChannel {
    /// The thread of the connections, kept running while the channel is
    /// used, also after the last clone of the connection is gone.
    background: Arc<Background>,
    read: Option<ChannelReadHalf>,
    write: Option<ChannelWriteHalf<Msg>>,
    /// Messages that came with the answer to the request.
    early: VecDeque<ChannelMsg>,
    /// How the command ended, once the machine said it.
    exit: Option<Exit>,
    /// Whether the last event was given, or the channel was detached.
    done: bool,
    /// Dropped when the channel is done, which stops the copy of the input.
    stop: Option<tokio::sync::watch::Sender<()>>,
    /// The kernel of the machine, for the numbers of signals.
    kernel: String,
}

impl SshChannel {
    /// The last event: the exit if the machine sent one, or a lost
    /// connection.
    fn end(&mut self, closed: bool) -> Event {
        self.done = true;
        self.stop = None;
        match self.exit {
            Some(exit) => Event::Exit(exit),
            None if closed => {
                Event::Lost("the machine closed the channel without an exit status".to_owned())
            }
            None => Event::Lost("the connection ended".to_owned()),
        }
    }
}

impl Channel for SshChannel {
    fn next(&mut self, wait: Option<Duration>) -> Option<Event> {
        let until = wait.map(|w| Instant::now() + w);
        loop {
            if self.done {
                return None;
            }
            let msg =
                match self.early.pop_front() {
                    Some(msg) => Some(msg),
                    None => {
                        let read = self.read.as_mut()?;
                        match until {
                            None => self.background.handle.block_on(read.wait()),
                            Some(until) => {
                                let left = until.saturating_duration_since(Instant::now());
                                match self.background.handle.block_on(async {
                                    tokio::time::timeout(left, read.wait()).await
                                }) {
                                    Ok(msg) => msg,
                                    Err(_) => return None,
                                }
                            }
                        }
                    }
                };
            match msg {
                Some(ChannelMsg::Data { data }) => {
                    return Some(Event::Output(Stream::Stdout, data.to_vec()));
                }
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                    return Some(Event::Output(Stream::Stderr, data.to_vec()));
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    self.exit = Some(Exit::Code(i32::try_from(exit_status).unwrap_or(i32::MAX)));
                }
                Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                    self.exit = Some(Exit::Signal(signal(&signal_name, &self.kernel)));
                }
                Some(ChannelMsg::Close) => return Some(self.end(true)),
                None => return Some(self.end(false)),
                Some(_) => {}
            }
        }
    }

    fn detach(mut self: Box<Self>) {
        // The channel stays open until the command ends. Without a reader,
        // the client drops what the machine sends.
        self.done = true;
        self.stop = None;
    }
}

impl Drop for SshChannel {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        self.stop = None;
        self.read = None;
        if let Some(write) = self.write.take() {
            self.background.handle.spawn(async move {
                let _ = write.signal(Sig::KILL).await;
                let _ = write.close().await;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_becomes_one_line_of_quoted_words() {
        let command: Vec<String> = ["sh", "-c", "eval \"$1\"", "it's", ""]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(line(&command), "'sh' '-c' 'eval \"$1\"' 'it'\\''s' ''");
    }

    #[test]
    fn signals_by_kernel() {
        assert_eq!(signal(&Sig::TERM, "Linux"), 15);
        assert_eq!(signal(&Sig::KILL, "Darwin"), 9);
        assert_eq!(signal(&Sig::USR1, "Linux"), 10);
        assert_eq!(signal(&Sig::USR1, "Darwin"), 30);
        assert_eq!(signal(&Sig::Custom("USR2".to_owned()), "Linux"), 12);
        assert_eq!(signal(&Sig::Custom("USR2".to_owned()), "Darwin"), 31);
    }
}

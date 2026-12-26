//! A command on the machine of a connection: one SSH channel of the type
//! `session` with an `exec` request (design/runtime.md, section 4.4).
//!
//! The command of `posix` is a list of fixed texts. SSH takes one line,
//! which the login shell of the user reads, so each element goes into
//! single quotes. The bootstrap of `posix` holds no single quote, no `!`
//! and no line feed, so the line means the same to every login shell.
//!
//! `russh` reads the connection in one task and puts the messages of each
//! channel into a queue of 100 messages, and it waits when one queue is
//! full. Output alone cannot fill it: `russh` joins what comes, and the
//! window of the channel limits it. But each new window for the input is a
//! message too, so a command that takes much input while nobody reads its
//! output would hold up every other channel of the connection. So a task of
//! each channel moves its messages into a queue of its own as they come, up
//! to [`HELD_MAX`] bytes of output, which the reader then takes. A thread of
//! its own copies the input in pieces of 64 KiB and then sends the end of
//! the input.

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
use tokio::sync::{Semaphore, mpsc, oneshot};

use super::{Background, Connection, Leaving, stream};
use crate::clock::Watch;
use crate::diag::Code;
use crate::host::posix::{Channel, Event, Input, POLL, Stop, Transport, not_started};
use crate::host::{Exit, Failure, Progress, Stream};
use crate::message::{Message, public};
use crate::say;

/// The size of the pieces of the input.
const PIECE: usize = 64 * 1024;

/// The most output that a channel holds for its reader. Past it, the task
/// of the channel waits, the machine gets no new window for the output, and
/// the command waits. The other channels of the connection go on.
const HELD_MAX: usize = 16 * 1024 * 1024;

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

pub(super) fn lost(machine: &str, why: impl Into<Message>) -> Failure {
    Failure::new(
        Code::CONNECTION_LOST,
        Progress::NotStarted,
        say!(
            "the connection to the machine {} is lost: {}",
            public(machine),
            why.into()
        ),
    )
}

/// How long the task of a request for a channel waits for the answer after
/// the time of the request is over. It keeps the connection open meanwhile.
/// Linux gives up a connection that nobody answers after about two minutes.
const LATE: Duration = Duration::from_secs(150);

/// Waits for `work`, and asks `stop` every [`POLL`]: its code ends the wait.
fn wait<T>(
    runtime: &tokio::runtime::Handle,
    stop: &Stop<'_>,
    work: impl Future<Output = T>,
) -> Result<T, Failure> {
    let mut work = pin!(work);
    loop {
        if let Some(code) = stop() {
            return Err(not_started(code));
        }
        let piece = async { tokio::time::timeout(POLL, work.as_mut()).await };
        if let Ok(done) = runtime.block_on(piece) {
            return Ok(done);
        }
    }
}

impl Connection {
    /// Opens a channel within `limit`, or `None` if the machine does not
    /// answer by then: for a command, or for a connection from the machine
    /// to the host and the port of `to`. The request is a task of its own:
    /// if the time is over or `stop` ends the wait, the task closes the
    /// channel that the machine opens later, which would otherwise count
    /// among the open channels of the connection.
    pub(super) fn open_channel(
        &self,
        to: Option<(String, u16)>,
        limit: Duration,
        stop: &Stop<'_>,
    ) -> Result<Option<Result<russh::Channel<Msg>, russh::Error>>, Failure> {
        let runtime = &self.open.background.handle;
        let (sender, mut opened) = oneshot::channel();
        let open = Arc::clone(&self.open);
        runtime.spawn(async move {
            let mut request = pin!(async {
                match to {
                    None => open.handle().channel_open_session().await,
                    Some((host, port)) => {
                        open.handle()
                            .channel_open_direct_tcpip(host, u32::from(port), "127.0.0.1", 0)
                            .await
                    }
                }
            });
            let answer = tokio::time::timeout(limit, request.as_mut()).await.ok();
            let late = answer.is_none();
            let unused = match sender.send(answer) {
                Err(Some(answer)) => answer.ok(),
                _ if late => match tokio::time::timeout(LATE, request).await {
                    Ok(answer) => answer.ok(),
                    Err(_) => None,
                },
                _ => None,
            };
            if let Some(channel) = unused {
                let _ = channel.close().await;
            }
        });
        match wait(runtime, stop, &mut opened) {
            Ok(answer) => Ok(answer.unwrap_or(None)),
            Err(failure) => {
                opened.close();
                if let Ok(Some(Ok(channel))) = opened.try_recv() {
                    runtime.spawn(async move {
                        let _ = channel.close().await;
                    });
                }
                Err(failure)
            }
        }
    }
}

impl Transport for Connection {
    fn start(
        &self,
        command: &[String],
        input: Input,
        stop: &Stop<'_>,
    ) -> Result<Box<dyn Channel>, Failure> {
        let open = &self.open;
        let machine = open.label.as_str();
        let runtime = &open.background.handle;
        let until = Instant::now() + open.limit;
        let mut pause = FIRST_PAUSE;
        let channel = loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.open_channel(None, left, stop)? {
                Some(Ok(channel)) => break channel,
                // A server that has too many channels open refuses one
                // more: OpenSSH says "connect failed" for a session over
                // MaxSessions, other servers say "resource shortage" or
                // "administratively prohibited".
                Some(Err(russh::Error::ChannelOpenFailure(
                    ChannelOpenFailure::ConnectFailed
                    | ChannelOpenFailure::AdministrativelyProhibited
                    | ChannelOpenFailure::ResourceShortage,
                ))) if Instant::now() + pause < until => {
                    wait(runtime, stop, async { tokio::time::sleep(pause).await })?;
                    pause = (pause * 2).min(LONGEST_PAUSE);
                }
                Some(Err(russh::Error::ChannelOpenFailure(reason))) => {
                    return Err(Failure::new(
                        Code::START_FAILED,
                        Progress::NotStarted,
                        say!(
                            "the machine {} refused to open a channel: {}",
                            public(machine),
                            public(format_args!("{reason:?}"))
                        ),
                    ));
                }
                Some(Err(e)) => return Err(lost(machine, say!("{}", e))),
                None => {
                    return Err(lost(
                        machine,
                        say!(
                            "it did not open a channel within {}s",
                            public(open.limit.as_secs_f64())
                        ),
                    ));
                }
            }
        };
        let (mut read, write) = channel.split();
        let mut early = VecDeque::new();
        let left = until.saturating_duration_since(Instant::now());
        let answered = wait(runtime, stop, async {
            tokio::time::timeout(left, async {
                write
                    .exec(true, line(command))
                    .await
                    .map_err(|e| lost(machine, say!("{}", e)))?;
                // The answer to the request comes before the output of the
                // command; anything else is kept for the reader.
                loop {
                    match read.wait().await {
                        Some(ChannelMsg::Success) => return Ok(()),
                        Some(ChannelMsg::Failure) => {
                            return Err(Failure::new(
                                Code::START_FAILED,
                                Progress::NotStarted,
                                say!("the machine {} refused to run a command", public(machine)),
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
        let failure = match answered {
            Ok(Ok(Ok(()))) => None,
            Ok(Ok(Err(failure))) | Err(failure) => Some(failure),
            Ok(Err(_)) => Some(lost(
                machine,
                say!(
                    "it did not answer a request within {}s",
                    public(open.limit.as_secs_f64())
                ),
            )),
        };
        if let Some(failure) = failure {
            // Without a close the machine would keep the channel, and a
            // shell that started would wait for its input.
            drop(read);
            runtime.spawn(async move {
                let _ = write.close().await;
            });
            return Err(failure);
        }
        let held = Held::new(&open.background, read);
        let (stop, stopped) = tokio::sync::watch::channel(());
        let writer = write.make_writer();
        let feeder = Arc::clone(&open.background);
        thread::spawn(move || feed(&feeder.handle, writer, input, stopped));
        Ok(Box::new(SshChannel {
            background: Arc::clone(&open.background),
            held,
            write: Some(write),
            early,
            exit: None,
            done: false,
            stop: Some(stop),
            kernel: open.kernel.clone(),
            leaving: Arc::clone(&open.leaving),
        }))
    }

    fn connect(
        &self,
        host: &str,
        port: u16,
        limit: Duration,
        watch: &Watch<'_>,
    ) -> Result<Box<dyn crate::host::Connection>, Failure> {
        stream::connect(self, host, port, limit, watch)
    }
}

/// The room in the queue of a channel that a message takes: the size of its
/// output, at most [`HELD_MAX`].
fn size(msg: &ChannelMsg) -> u32 {
    let n = match msg {
        ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => data.len(),
        _ => 0,
    };
    u32::try_from(n.min(HELD_MAX)).unwrap_or(u32::MAX)
}

/// Whether the machine closed a channel, or its connection ended.
pub(super) type Closed = tokio::sync::watch::Receiver<bool>;

/// Moves the messages of a channel into its queue as the connection gives
/// them. When the reader is gone, `room` is closed, and the task drops what
/// comes until the channel ends. Sets `closed` at the end.
async fn drain(
    mut read: ChannelReadHalf,
    held: mpsc::UnboundedSender<ChannelMsg>,
    room: Arc<Semaphore>,
    closed: tokio::sync::watch::Sender<bool>,
) {
    while let Some(msg) = read.wait().await {
        let n = size(&msg);
        if n > 0 {
            match room.acquire_many(n).await {
                Ok(permit) => permit.forget(),
                Err(_) => continue,
            }
        }
        let last = matches!(msg, ChannelMsg::Close);
        if held.send(msg).is_err() {
            room.close();
        }
        if last {
            closed.send_replace(true);
        }
    }
    closed.send_replace(true);
}

/// The queue of a channel, which its task fills.
pub(super) struct Held {
    /// The thread of the connections, kept running while the channel is
    /// used, also after the last clone of the connection is gone.
    background: Arc<Background>,
    /// The messages that the task took from the connection.
    messages: Option<mpsc::UnboundedReceiver<ChannelMsg>>,
    /// The output that the queue may still take.
    room: Arc<Semaphore>,
    /// Whether the machine closed the channel.
    closed: Closed,
}

impl Held {
    pub(super) fn new(background: &Arc<Background>, read: ChannelReadHalf) -> Held {
        let room = Arc::new(Semaphore::new(HELD_MAX));
        let (close, closed) = tokio::sync::watch::channel(false);
        let (sender, messages) = mpsc::unbounded_channel();
        let task = drain(read, sender, Arc::clone(&room), close);
        background.handle.spawn(task);
        Held {
            background: Arc::clone(background),
            messages: Some(messages),
            room,
            closed,
        }
    }

    /// The next message, `None` when the channel has ended, or nothing when
    /// `until` passes first.
    pub(super) fn take(&mut self, until: Option<Instant>) -> Option<Option<ChannelMsg>> {
        let messages = self.messages.as_mut()?;
        let runtime = &self.background.handle;
        let msg = match until {
            None => runtime.block_on(messages.recv()),
            Some(until) => {
                let left = until.saturating_duration_since(Instant::now());
                runtime
                    .block_on(async { tokio::time::timeout(left, messages.recv()).await })
                    .ok()?
            }
        };
        if let Some(msg) = &msg {
            self.room.add_permits(size(msg) as usize);
        }
        Some(msg)
    }

    /// Whether the machine closed the channel or the connection ended. The
    /// queue can still hold what came before. A write has to ask this: it
    /// waits for new window, and none comes after the end.
    pub(super) fn closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Takes no more output. The task drops what the machine still sends.
    pub(super) fn close(&mut self) {
        self.room.close();
        self.messages = None;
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
    held: Held,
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
    /// The channels that the connection waits for.
    leaving: Arc<Leaving>,
}

impl SshChannel {
    /// The last event: the exit if the machine sent one, or a lost
    /// connection.
    fn end(&mut self, closed: bool) -> Event {
        self.done = true;
        self.stop = None;
        self.held.close();
        match self.exit {
            Some(exit) => Event::Exit(exit),
            None if closed => {
                Event::Lost("the machine closed the channel without an exit status".into())
            }
            None => Event::Lost("the connection ended".into()),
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
            let msg = match self.early.pop_front() {
                Some(msg) => Some(msg),
                None => self.held.take(until)?,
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
        // its task drops what the machine sends.
        self.done = true;
        self.stop = None;
        self.held.close();
    }

    fn leave(self: Box<Self>) {
        self.leaving.add(self.held.closed.clone());
        self.detach();
    }
}

impl Drop for SshChannel {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        self.stop = None;
        self.held.close();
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

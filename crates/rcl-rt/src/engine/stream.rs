//! The streams of a try (network.md, section 10).
//!
//! `fs.stream` makes a value that holds a path and the session of its step.
//! Only an operation reads it. [`Streams::open`] then says how: from the
//! path, if the file is on the machine that the operation works on, or
//! with a reader. For a reader the engine makes the session of the file
//! ready inside the try that reads, so every try reads the file from its
//! start. A connection that is lost during the read is the one of the file
//! and not the one of the operation.

use std::io::{self, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::run::Engine;
use super::session::{Need, Ready, Session};
use crate::diag::Code;
use crate::host::{Failure, OpScope, Progress, Source};
use crate::value::{Stream, Value};

/// The streams of a try, as the engine gives them to an operation.
pub trait Streams {
    /// The stream of the file at `path` on the machine of the step: the
    /// output of `fs.stream`. It opens nothing.
    fn stream(&self, path: &str) -> Value;

    /// Says where the operation reads the bytes of `stream` in this try. A
    /// file on another machine is opened, on a session that is made ready
    /// for it. A failure of the session has the progress `NotStarted`, and
    /// one of the file the progress of its code.
    fn open(&self, stream: &Stream) -> Result<Source<'static>, Failure>;
}

/// The streams of a try of an operation.
pub(super) struct TryStreams<'e, 's, 'r> {
    pub engine: &'e Engine<'s, 'r>,
    /// The session of the step.
    pub target: Option<&'e Arc<Session>>,
    /// What the opening of a session needs from the try.
    pub need: Need<'e>,
    /// Whether the connection of a file was lost in this try.
    pub lost: Arc<AtomicBool>,
}

impl Streams for TryStreams<'_, '_, '_> {
    fn stream(&self, path: &str) -> Value {
        let session = self.target.expect("fs.stream has a session");
        // The machine of the program has one name, whatever the name of its
        // session is (network.md, section 10.5).
        let name = if session.is_program() {
            "local"
        } else {
            &session.name
        };
        Value::stream(Stream::new(path, name, Arc::clone(session) as _))
    }

    fn open(&self, stream: &Stream) -> Result<Source<'static>, Failure> {
        let session = Arc::downcast::<Session>(Arc::clone(stream.source()))
            .expect("the engine made the stream");
        if self.target.is_some_and(|target| {
            Arc::ptr_eq(target, &session) || (target.is_program() && session.is_program())
        }) {
            return Ok(Source::File(stream.file().to_owned()));
        }
        let ready = self.engine.ready(&session, &self.need)?;
        let machine = ready.machine(self.engine.env.target);
        // A scripted machine answers per operation: this read has the name
        // `fs.open`.
        let path = Value::str(stream.file());
        let scoped = machine.scoped(OpScope {
            name: "fs.open",
            names: &["path"],
            values: std::slice::from_ref(&path),
        });
        let opened = scoped
            .as_deref()
            .unwrap_or(machine)
            .open(stream.file(), &self.need.watch);
        drop(scoped);
        let mut reader = Reader {
            from: Box::new(io::empty()),
            session: Arc::clone(&session),
            ready: ready.clone(),
            lost: Arc::clone(&self.lost),
        };
        match opened {
            Ok((_, from)) => {
                reader.from = from;
                Ok(Source::Reader(Box::new(reader)))
            }
            Err(failure) => Err(reader.failed(failure)),
        }
    }
}

/// The reader of a file on another machine.
struct Reader {
    from: Box<dyn Read + Send>,
    session: Arc<Session>,
    ready: Ready,
    lost: Arc<AtomicBool>,
}

impl Reader {
    /// Notes a lost connection: the next operation that needs the session
    /// opens it again (sessions.md, section 2.3). What the operation did
    /// with the bytes that it got is known, although a lost connection
    /// leaves the outcome of a call on that machine unknown. After a deadline
    /// and a cancellation the outcome of every operation is unknown.
    fn failed(&self, mut failure: Failure) -> Failure {
        if failure.code == Code::CONNECTION_LOST {
            self.session.lose(&self.ready);
            self.lost.store(true, Ordering::SeqCst);
        }
        if failure.progress == Progress::Unknown && !failure.is_stop() {
            failure.progress = Progress::Completed;
        }
        failure
    }
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.from.read(buf).map_err(|e| match Failure::from_io(e) {
            Ok(failure) => self.failed(failure).into(),
            Err(e) => e,
        })
    }
}

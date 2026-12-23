//! The value of the type `stream` (network.md, section 10): a reference to a
//! file on a machine.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

/// A reference to the bytes of a file: its path, the session of its
/// machine, and what the engine needs to read it there.
#[derive(Clone)]
pub struct Stream {
    file: String,
    session: String,
    source: Arc<dyn Any + Send + Sync>,
}

impl Stream {
    /// The stream of the file at the path `file` on the machine of the
    /// session with the name `session`. `source` is what the engine reads
    /// the file with; this crate only carries it.
    pub fn new(file: &str, session: &str, source: Arc<dyn Any + Send + Sync>) -> Stream {
        Stream {
            file: file.to_owned(),
            session: session.to_owned(),
            source,
        }
    }

    /// The path of the file, as the scenario gives it.
    pub fn file(&self) -> &str {
        &self.file
    }

    /// The name of the session, or an empty text where no session is
    /// named: in a call of the world protocol, whose machine is known.
    pub fn session(&self) -> &str {
        &self.session
    }

    /// What the engine gave to [`Stream::new`].
    pub fn source(&self) -> &Arc<dyn Any + Send + Sync> {
        &self.source
    }
}

impl fmt::Debug for Stream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Stream")
            .field("file", &self.file)
            .field("session", &self.session)
            .finish_non_exhaustive()
    }
}

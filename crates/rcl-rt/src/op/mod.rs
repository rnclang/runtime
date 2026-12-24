//! The primitive operations of the runtime.
//!
//! Each operation is a static value that implements
//! [`Operation`](crate::engine::Operation). Its facts are a constant of
//! [`contract`], which the build script generates from the contract file.
//! A program refers to an operation by its symbol, so a program
//! holds only the operations that its scenario uses. `sh` is not an
//! operation of the runtime: the plan holds the `exec` that it is
//! (operations.md, section 3.7). `probe` is a form of `exec` that the
//! engine performs (section 3.8).

pub mod contract;
pub mod directory;
pub mod exec;
pub mod fail;
pub mod file;
pub mod fs;
pub mod link;
pub mod message;
pub mod net;
pub mod probe;
pub mod prompt;
pub mod random;
pub mod reboot;
pub mod sleep;

pub use directory::DIRECTORY;
pub use exec::EXEC;
pub use fail::FAIL;
pub use file::FILE;
pub use fs::{FS_BYTES, FS_LIST, FS_READ, FS_STAT, FS_STREAM};
pub use link::LINK;
pub use message::MESSAGE;
pub use net::{
    HTTP_CHECK, HTTP_DELETE, HTTP_GET, HTTP_PATCH, HTTP_POST, HTTP_PUT, NET_CHECK, NET_DOWNLOAD,
    NET_UPLOAD,
};
pub use probe::PROBE;
pub use prompt::{PROMPT, PROMPT_SECRET};
pub use random::RANDOM_STRING;
pub use reboot::REBOOT;
pub use sleep::SLEEP;

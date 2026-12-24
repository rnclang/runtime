//! The descriptors 0, 1 and 2 of a program: its standard input, output and
//! error.
//!
//! A caller can start a program with some of them closed, as `program >&-`
//! does. Then the next file that the program opens gets the free number, and
//! what the program writes to its output goes into that file. The start code
//! of a Rust program prevents this, but the `main` of a built program is not
//! one.

use std::fs::File;
use std::io;
use std::os::fd::FromRawFd;

/// The open file behind a descriptor that the caller of the program handed
/// over for one use. The descriptor is closed with the file.
pub(super) fn take(fd: i32) -> io::Result<File> {
    // SAFETY: fcntl(2) with F_GETFD only asks whether the descriptor is open.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
        return Err(io::Error::from_raw_os_error(libc::EBADF));
    }
    // SAFETY: the descriptor is open, and the program has no other owner for
    // it.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Those of the descriptors 0, 1 and 2 that the caller of the program did
/// not open, one bit for each.
#[derive(Clone, Copy, Debug, Default)]
pub struct Closed(u8);

impl Closed {
    /// Whether the descriptor `fd` is one of them.
    pub(super) fn has(self, fd: i32) -> bool {
        matches!(fd, 0..=2) && self.0 & (1 << fd) != 0
    }

    /// Those of both.
    pub(super) fn and(self, other: Closed) -> Closed {
        Closed(self.0 | other.0)
    }
}

/// Opens `/dev/null` for each of the descriptors 0, 1 and 2 that is closed,
/// and gives these. Call it before the program opens anything, and while it
/// has one thread.
pub fn fill() -> Closed {
    let mut closed = Closed::default();
    for fd in 0..=2 {
        // SAFETY: fcntl(2) with F_GETFD only asks whether the descriptor is
        // open.
        if unsafe { libc::fcntl(fd, libc::F_GETFD) } != -1 {
            continue;
        }
        // SAFETY: the path is a C string. The new descriptor has the lowest
        // free number, and the numbers below `fd` are in use. A process that
        // the program starts can inherit it, as every standard descriptor.
        if unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDWR) } != fd {
            // A run could damage its own files. The start code of a Rust
            // program aborts here too.
            std::process::abort();
        }
        closed.0 |= 1 << fd;
    }
    closed
}

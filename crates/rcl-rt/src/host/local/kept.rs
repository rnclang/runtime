//! What a file that replaces another takes from it besides the owner, the
//! group, the mode and the SELinux label: its ACL and its extended
//! attributes (operations.md, section 4.2).

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Gives `to` the ACL and the attributes of the file `from`. An ACL that
/// `to` has from its directory is replaced. On Linux the ACL gives no user a
/// right before the mode of `to` is set: until then its mask is empty.
pub(super) fn keep(from: &Path, to: &File) -> io::Result<()> {
    let from = CString::new(from.as_os_str().as_bytes())?;
    system::attributes(&from, to)?;
    system::acl(&from, to)
}

/// Takes away the ACL that `to` has from its directory. Most files have none,
/// and a file system without ACLs can refuse the call, so it is made only for
/// one that is there.
pub(super) fn clear(to: &File) -> io::Result<()> {
    system::clear(to)
}

/// Reads a value whose length can change: `read` gets a buffer and gives
/// what the system does. An empty buffer asks for the length.
fn grown(read: impl Fn(&mut [u8]) -> libc::ssize_t) -> io::Result<Vec<u8>> {
    loop {
        let Ok(len) = usize::try_from(read(&mut [])) else {
            return Err(io::Error::last_os_error());
        };
        let mut buf = vec![0; len];
        if len == 0 {
            return Ok(buf);
        }
        match usize::try_from(read(&mut buf)) {
            Ok(n) => {
                buf.truncate(n);
                return Ok(buf);
            }
            Err(_) => {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(libc::ERANGE) {
                    return Err(e);
                }
            }
        }
    }
}

/// The names in a list of the system, each with a NUL at its end.
fn names(list: &[u8]) -> impl Iterator<Item = &CStr> {
    list.split_inclusive(|b| *b == 0)
        .filter_map(|name| CStr::from_bytes_with_nul(name).ok())
}

/// `None` for an error that says that there is no attribute, or that the file
/// system has none.
fn if_any<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if matches!(e.raw_os_error(), Some(system::NONE | libc::ENOTSUP)) => Ok(None),
        Err(e) => Err(e),
    }
}

fn done(rc: libc::c_int) -> io::Result<()> {
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::*;

    pub(super) const NONE: i32 = libc::ENODATA;

    /// The ACL of a file, as the kernel gives it to a program.
    const ACL: &CStr = c"system.posix_acl_access";

    // The format of the attribute, from linux/posix_acl_xattr.h: a version,
    // and entries of a tag, the rights and an id, in little-endian order.
    const VERSION: usize = 4;
    const ENTRY: usize = 8;
    const MASK: u16 = 0x10;
    const OTHER: u16 = 0x20;

    fn get(path: &CStr, name: &CStr) -> io::Result<Vec<u8>> {
        // SAFETY: both names are C strings, and the buffer has the length
        // that is given.
        grown(|buf| unsafe {
            libc::lgetxattr(
                path.as_ptr(),
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        })
    }

    fn set(file: &File, name: &CStr, value: &[u8]) -> io::Result<()> {
        // SAFETY: as in `get`.
        done(unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        })
    }

    /// The attributes of the users. The other ones belong to the system or
    /// to the old content, such as the capabilities of a program.
    pub(super) fn attributes(from: &CStr, to: &File) -> io::Result<()> {
        // SAFETY: as in `get`.
        let list = grown(|buf| unsafe {
            libc::llistxattr(from.as_ptr(), buf.as_mut_ptr().cast(), buf.len())
        });
        let Some(list) = if_any(list)? else {
            return Ok(());
        };
        for name in names(&list).filter(|n| n.to_bytes().starts_with(b"user.")) {
            // Somebody can remove an attribute after the list was read.
            if let Some(value) = if_any(get(from, name))? {
                set(to, name, &value)?;
            }
        }
        Ok(())
    }

    pub(super) fn acl(from: &CStr, to: &File) -> io::Result<()> {
        let Some(mut acl) = if_any(get(from, ACL))? else {
            return clear(to);
        };
        silence(&mut acl);
        set(to, ACL, &acl)
    }

    /// Empties the mask and the rights of the other users, which `chmod`
    /// sets from the mode.
    fn silence(acl: &mut [u8]) {
        let entries = acl.get_mut(VERSION..).unwrap_or_default();
        for entry in entries.as_chunks_mut::<ENTRY>().0 {
            let tag = u16::from_le_bytes([entry[0], entry[1]]);
            if tag == MASK || tag == OTHER {
                entry[2..4].fill(0);
            }
        }
    }

    pub(super) fn clear(to: &File) -> io::Result<()> {
        let fd = to.as_raw_fd();
        // SAFETY: the name is a C string, and the call with the length 0
        // writes nothing.
        let len = unsafe { libc::fgetxattr(fd, ACL.as_ptr(), std::ptr::null_mut(), 0) };
        if len < 0 {
            return Ok(());
        }
        // SAFETY: the name is a C string.
        done(unsafe { libc::fremovexattr(fd, ACL.as_ptr()) })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_silent_acl_keeps_its_entries() {
            let entry = |tag: u16, rights: u16, id: u32| {
                let mut e = tag.to_le_bytes().to_vec();
                e.extend(rights.to_le_bytes());
                e.extend(id.to_le_bytes());
                e
            };
            let acl = |mask, other| {
                let mut all = 2u32.to_le_bytes().to_vec();
                for e in [
                    entry(0x01, 6, u32::MAX),
                    entry(0x02, 4, 1),
                    entry(0x04, 5, u32::MAX),
                    entry(MASK, mask, u32::MAX),
                    entry(OTHER, other, u32::MAX),
                ] {
                    all.extend(e);
                }
                all
            };
            let mut made = acl(7, 4);
            silence(&mut made);
            assert_eq!(made, acl(0, 0));
        }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::*;

    pub(super) const NONE: i32 = libc::ENOATTR;

    type Acl = *mut libc::c_void;

    /// `ACL_TYPE_EXTENDED` of sys/acl.h, the only type that macOS has.
    const EXTENDED: libc::c_int = 0x100;

    /// `XATTR_OPERATION_INTENT_SAVE` of xattr_flags.h: a new file with the
    /// next version of a document takes the place of the old one.
    const SAVE: libc::c_uint = 2;

    unsafe extern "C" {
        fn acl_init(count: libc::c_int) -> Acl;
        fn acl_get_file(path: *const libc::c_char, kind: libc::c_int) -> Acl;
        fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> Acl;
        fn acl_set_fd_np(fd: libc::c_int, acl: Acl, kind: libc::c_int) -> libc::c_int;
        fn acl_free(acl: Acl) -> libc::c_int;
        fn xattr_preserve_for_intent(
            name: *const libc::c_char,
            intent: libc::c_uint,
        ) -> libc::c_int;
    }

    fn get(path: &CStr, name: &CStr) -> io::Result<Vec<u8>> {
        // SAFETY: both names are C strings, and the buffer has the length
        // that is given.
        grown(|buf| unsafe {
            libc::getxattr(
                path.as_ptr(),
                name.as_ptr(),
                pointer(buf).cast(),
                buf.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        })
    }

    /// The calls of macOS give the length only without a buffer.
    fn pointer(buf: &mut [u8]) -> *mut u8 {
        if buf.is_empty() {
            std::ptr::null_mut()
        } else {
            buf.as_mut_ptr()
        }
    }

    /// The attributes that macOS keeps when a program saves a document.
    pub(super) fn attributes(from: &CStr, to: &File) -> io::Result<()> {
        // SAFETY: as in `get`.
        let list = grown(|buf| unsafe {
            libc::listxattr(
                from.as_ptr(),
                pointer(buf).cast(),
                buf.len(),
                libc::XATTR_NOFOLLOW,
            )
        });
        let Some(list) = if_any(list)? else {
            return Ok(());
        };
        for name in names(&list) {
            // SAFETY: the name is a C string.
            if unsafe { xattr_preserve_for_intent(name.as_ptr(), SAVE) } == 0 {
                continue;
            }
            // Somebody can remove an attribute after the list was read.
            let Some(value) = if_any(get(from, name))? else {
                continue;
            };
            // SAFETY: as in `get`.
            done(unsafe {
                libc::fsetxattr(
                    to.as_raw_fd(),
                    name.as_ptr(),
                    value.as_ptr().cast(),
                    value.len(),
                    0,
                    0,
                )
            })?;
        }
        Ok(())
    }

    pub(super) fn acl(from: &CStr, to: &File) -> io::Result<()> {
        // SAFETY: the path is a C string.
        let acl = unsafe { acl_get_file(from.as_ptr(), EXTENDED) };
        if acl.is_null() {
            let e = io::Error::last_os_error();
            // A file without an ACL.
            return match e.raw_os_error() {
                Some(libc::ENOENT | libc::ENOTSUP) => clear(to),
                _ => Err(e),
            };
        }
        give(to, acl)
    }

    pub(super) fn clear(to: &File) -> io::Result<()> {
        // SAFETY: the descriptor is open, and the ACL is freed once.
        unsafe {
            let there = acl_get_fd_np(to.as_raw_fd(), EXTENDED);
            if there.is_null() {
                return Ok(());
            }
            acl_free(there);
        }
        // SAFETY: the call takes any number.
        let empty = unsafe { acl_init(0) };
        if empty.is_null() {
            return Err(io::Error::last_os_error());
        }
        give(to, empty)
    }

    /// Sets the ACL and frees it.
    fn give(to: &File, acl: Acl) -> io::Result<()> {
        // SAFETY: `acl` comes from the system and is not used after this.
        unsafe {
            let given = done(acl_set_fd_np(to.as_raw_fd(), acl, EXTENDED));
            acl_free(acl);
            given
        }
    }
}

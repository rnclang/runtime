//! Owners and groups by name or ID (design/runtime.md, section 4.2).
//!
//! A text of decimal digits is an ID. A name is looked up in `/etc/passwd`
//! or `/etc/group` first. Then, on Linux and the other systems, with
//! `getent` if the machine has it: a static program has no other name
//! service. On macOS, whose users are in its directory service and not in
//! the files, a program links the system library, so it asks that.

use std::fs;

use crate::diag::Code;
use crate::host::{Failure, Progress};

/// The ID of a user.
pub(super) fn user(name: &str) -> Result<u32, Failure> {
    resolve(name, Database::Users)
}

/// The ID of a group.
pub(super) fn group(name: &str) -> Result<u32, Failure> {
    resolve(name, Database::Groups)
}

#[derive(Clone, Copy)]
enum Database {
    Users,
    Groups,
}

impl Database {
    fn what(self) -> &'static str {
        match self {
            Database::Users => "user",
            Database::Groups => "group",
        }
    }

    fn file(self) -> &'static str {
        match self {
            Database::Users => "/etc/passwd",
            Database::Groups => "/etc/group",
        }
    }
}

fn resolve(name: &str, database: Database) -> Result<u32, Failure> {
    let what = database.what();
    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
        return name.parse().map_err(|_| {
            Failure::new(
                Code::FILE_ERROR,
                Progress::Completed,
                format!("the {what} ID {name} is too large"),
            )
        });
    }
    let found = fs::read_to_string(database.file())
        .ok()
        .and_then(|text| find(&text, name))
        .or_else(|| service(database, name));
    found.ok_or_else(|| {
        Failure::new(
            Code::FILE_ERROR,
            Progress::Completed,
            format!("the machine local knows no {what} named {name}"),
        )
    })
}

/// The ID of `name` in lines of the form `name:password:id:...`.
fn find(text: &str, name: &str) -> Option<u32> {
    text.lines().find_map(|line| {
        let mut fields = line.split(':');
        if fields.next()? != name {
            return None;
        }
        fields.next()?;
        fields.next()?.parse().ok()
    })
}

#[cfg(not(target_vendor = "apple"))]
fn service(database: Database, name: &str) -> Option<u32> {
    use std::process::{Command, Stdio};
    let key = match database {
        Database::Users => "passwd",
        Database::Groups => "group",
    };
    let getent = ["/usr/bin/getent", "/bin/getent", "/usr/sbin/getent"]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())?;
    let output = Command::new(getent)
        .arg(key)
        .arg(name)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    find(std::str::from_utf8(&output.stdout).ok()?, name)
}

#[cfg(target_vendor = "apple")]
fn service(database: Database, name: &str) -> Option<u32> {
    let c = std::ffi::CString::new(name).ok()?;
    let mut buf = vec![0 as libc::c_char; 16 * 1024];
    match database {
        Database::Users => {
            // SAFETY: an all-zero `passwd` is a valid value of the struct;
            // getpwnam_r fills it.
            let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
            let mut out: *mut libc::passwd = std::ptr::null_mut();
            // SAFETY: every pointer is valid for the call, and `buf` has
            // the length that is given.
            let rc = unsafe {
                libc::getpwnam_r(
                    c.as_ptr(),
                    &mut entry,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut out,
                )
            };
            (rc == 0 && !out.is_null()).then_some(entry.pw_uid)
        }
        Database::Groups => {
            // SAFETY: as for `passwd`.
            let mut entry: libc::group = unsafe { std::mem::zeroed() };
            let mut out: *mut libc::group = std::ptr::null_mut();
            // SAFETY: as for getpwnam_r.
            let rc = unsafe {
                libc::getgrnam_r(
                    c.as_ptr(),
                    &mut entry,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut out,
                )
            };
            (rc == 0 && !out.is_null()).then_some(entry.gr_gid)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::find;

    #[test]
    fn a_line_gives_the_id_of_its_name() {
        let text =
            "# comment\nroot:x:0:0:root:/root:/bin/sh\nweb:x:33:33::/var/www:/bin/false\nbad:x\n";
        let rows = [
            ("root", Some(0)),
            ("web", Some(33)),
            ("we", None),
            ("bad", None),
            ("nobody", None),
        ];
        for (name, want) in rows {
            assert_eq!(find(text, name), want, "{name}");
        }
    }
}

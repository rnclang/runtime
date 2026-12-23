//! Where the record of a run goes (tool.md, "The directory"), and which
//! user and machine it names. [`crate::event::record`] writes the record.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::event::record::Sources;

/// The variable that names the directory of the records, or is `off`.
pub const ENV: &str = "RUNCIL_HISTORY";

/// The variable with the number of days that a record is kept.
pub const DAYS_ENV: &str = "RUNCIL_HISTORY_DAYS";

/// The number of days without [`DAYS_ENV`].
const DAYS: u64 = 90;

/// The directory of root, which has no file of a run in the home directory
/// of a user.
const ROOT: &str = if cfg!(target_vendor = "apple") {
    "/var/db/runcil/history"
} else {
    "/var/lib/runcil/history"
};

/// What the command line says about the record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Choice {
    /// Nothing: the environment and the user decide.
    #[default]
    Default,
    /// `--history`: this directory.
    Directory(String),
    /// `--no-history`: no record.
    Off,
}

/// The variables of the environment and the user that decide where the
/// record goes.
#[derive(Clone, Debug, Default)]
pub struct Surroundings {
    /// The value of `RUNCIL_HISTORY`.
    pub history: Option<OsString>,
    /// The value of `RUNCIL_HISTORY_DAYS`.
    pub days: Option<OsString>,
    /// The value of `XDG_STATE_HOME`.
    pub state_home: Option<OsString>,
    /// The value of `HOME`.
    pub home: Option<OsString>,
    /// The id of the user; 0 is root.
    pub user: u32,
}

impl Surroundings {
    /// The surroundings of this program.
    pub fn system() -> Surroundings {
        Surroundings {
            history: std::env::var_os(ENV),
            days: std::env::var_os(DAYS_ENV),
            state_home: std::env::var_os("XDG_STATE_HOME"),
            home: std::env::var_os("HOME"),
            // SAFETY: geteuid(2) has no arguments and cannot fail.
            user: unsafe { libc::geteuid() },
        }
    }

    /// The directory of the record, or `None` if the record is off. An
    /// error is the text of a warning.
    pub fn directory(&self, choice: &Choice) -> Result<Option<PathBuf>, String> {
        let set = |value: &Option<OsString>| value.clone().filter(|v| !v.is_empty());
        match choice {
            Choice::Off => return Ok(None),
            Choice::Directory(dir) => return Ok(Some(PathBuf::from(dir))),
            Choice::Default => {}
        }
        if let Some(dir) = set(&self.history) {
            return Ok((dir != "off").then(|| PathBuf::from(dir)));
        }
        if let Some(dir) = &self.state_home
            && Path::new(dir).is_absolute()
        {
            return Ok(Some(Path::new(dir).join("runcil/history")));
        }
        if self.user == 0 {
            return Ok(Some(PathBuf::from(ROOT)));
        }
        match set(&self.home) {
            Some(home) => Ok(Some(Path::new(&home).join(".local/state/runcil/history"))),
            None => Err(format!(
                "the record of the run cannot be written: the variable HOME is not set; \
                 name a directory with --history or {ENV}"
            )),
        }
    }

    /// The number of days that a record is kept; 0 keeps every record. An
    /// error is the text of a warning, and no record is removed then.
    pub fn days(&self) -> Result<u64, String> {
        let Some(value) = &self.days else {
            return Ok(DAYS);
        };
        value
            .to_str()
            .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            // A number above the range is more days than any record has.
            .map(|v| v.parse().unwrap_or(u64::MAX))
            .ok_or_else(|| {
                format!(
                    "{DAYS_ENV} is not a whole number of days: {value:?}; \
                     no old record is removed"
                )
            })
    }

    /// The name of the user, or the id of a user without a name.
    pub(super) fn user_name(&self) -> String {
        crate::host::local::user_name(self.user).unwrap_or_else(|| self.user.to_string())
    }
}

/// The host name of this machine.
pub(super) fn machine_name() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the pointer and the length describe the buffer. The last
    // byte is not given away, so the name ends with a zero in any case.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) };
    let name = std::ffi::CStr::from_bytes_until_nul(&buf).unwrap_or_default();
    if rc != 0 || name.is_empty() {
        return "localhost".to_owned();
    }
    OsStr::to_string_lossy(std::os::unix::ffi::OsStrExt::from_bytes(name.to_bytes())).into_owned()
}

/// What a run needs for its record.
#[derive(Clone, Copy, Debug)]
pub(super) struct History<'a> {
    pub(super) surroundings: &'a Surroundings,
    pub(super) sources: &'a Sources,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn around(history: &str, state_home: &str, home: &str, user: u32) -> Surroundings {
        let set = |v: &str| (v != "-").then(|| OsString::from(v));
        Surroundings {
            history: set(history),
            days: None,
            state_home: set(state_home),
            home: set(home),
            user,
        }
    }

    #[test]
    fn the_first_entry_of_the_list_that_applies_names_the_directory() {
        let dir = |d: &str| Choice::Directory(d.to_owned());
        let rows = [
            (Choice::Off, around("/v", "/s", "/h", 0), Ok(None)),
            (dir("d"), around("off", "/s", "/h", 0), Ok(Some("d"))),
            (Choice::Default, around("/v", "/s", "/h", 0), Ok(Some("/v"))),
            (Choice::Default, around("off", "/s", "/h", 0), Ok(None)),
            (
                Choice::Default,
                around("", "/s", "/h", 0),
                Ok(Some("/s/runcil/history")),
            ),
            (Choice::Default, around("-", "s", "/h", 0), Ok(Some(ROOT))),
            (Choice::Default, around("-", "-", "-", 0), Ok(Some(ROOT))),
            (
                Choice::Default,
                around("-", "", "/h", 501),
                Ok(Some("/h/.local/state/runcil/history")),
            ),
            (Choice::Default, around("-", "-", "-", 501), Err(())),
            (Choice::Default, around("-", "-", "", 501), Err(())),
        ];
        for (choice, around, want) in rows {
            let got = around.directory(&choice).map_err(|_| ());
            let want = want.map(|dir| dir.map(PathBuf::from));
            assert_eq!(got, want, "{choice:?} {around:?}");
        }
    }

    #[test]
    fn the_days_are_a_whole_number_from_zero() {
        let rows = [
            (None, Some(DAYS)),
            (Some("0"), Some(0)),
            (Some("007"), Some(7)),
            (Some("99999999999999999999999"), Some(u64::MAX)),
            (Some(""), None),
            (Some("-1"), None),
            (Some("+1"), None),
            (Some("1.5"), None),
            (Some(" 1"), None),
        ];
        for (value, want) in rows {
            let around = Surroundings {
                days: value.map(OsString::from),
                ..Surroundings::default()
            };
            assert_eq!(around.days().ok(), want, "{value:?}");
        }
    }
}

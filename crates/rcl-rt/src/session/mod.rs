//! Session types, the connections that they open, and the provider of a run
//! (design/runtime.md, sections 13.15 and 13.19).
//!
//! A session type is a constant of the runtime that a table names by the
//! address of its symbol `rcl_session_…`, as a step names an operation. It
//! holds the facts of its contract ([`SessionInfo`]), which the build
//! script generates, and one call: [`SessionType::open`], one try to reach
//! the machine. The engine owns the rest of the life of a session: the
//! tries, the waits between them, the events, the operations that wait for
//! one opening, a lost connection and the closing.
//!
//! A try gives a [`Connection`]: the machine that the operations work on,
//! the transport that a session working through this one starts its
//! commands with, whether the connection has ended, and a way to end it.
//!
//! The engine does not call `open` itself. It asks the [`Provider`] of the
//! run, one of its parameters. The provider of a program, [`Direct`], calls
//! `open` of the type with the [`Means`] of the run, what the types share;
//! a scripted host gives connections of its own.

pub mod local;
pub mod ssh;
pub mod sudo;

use std::any::Any;
use std::sync::{Arc, Mutex, PoisonError};

use crate::clock::Watch;
use crate::diag::Code;
use crate::engine::{Level, Sensitive};
use crate::host::posix::Transport;
use crate::host::{Failure, Machine, Progress};
use crate::message::{Message, Quote, public};
use crate::say;
use crate::value::{Kind, Value};

/// The facts of a session type that the engine needs: what its contract
/// says (contracts/README.md).
#[derive(Debug)]
pub struct SessionInfo {
    /// The name of the contract, such as `core`.
    pub contract: &'static str,
    /// The name of the session type in its contract, such as `sudo`.
    pub name: &'static str,
    /// The settings, in the order of the contract.
    pub settings: &'static [Setting],
    /// The index of the setting whose value is a session, such as `via`.
    /// A type has at most one.
    pub via: Option<usize>,
    /// Where a session of the type gets its profile.
    pub profile: Profile,
    /// The capability `reconnect`: a session can connect again after it
    /// lost its machine.
    pub reconnect: bool,
    /// The capability `concurrentOperations`: a session can perform several
    /// operations at the same time.
    pub concurrent: bool,
}

impl SessionInfo {
    /// The name of the session type as `abi.json` has it: the contract and
    /// the type, such as `core/sudo`.
    pub fn plan_name(&self) -> String {
        format!("{}/{}", self.contract, self.name)
    }

    /// The index of the setting `name` in the order of the contract.
    pub fn setting_index(&self, name: &str) -> Option<usize> {
        self.settings.iter().position(|s| s.name == name)
    }

    /// Whether a session of the type is the machine of the program: the
    /// profile `build`. Such a session is never opened or closed.
    pub fn program(&self) -> bool {
        self.profile == Profile::Build
    }

    /// Whether a session of the type works through the target when its
    /// setting that holds a session is not given: the profile
    /// `{session: a}`.
    pub fn through_target(&self) -> bool {
        matches!(self.profile, Profile::Session(_))
    }
}

/// The key `profile` of a session type (contracts/README.md, "The profile
/// of a session type").
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profile {
    /// `build`: the session is on the machine of the program.
    Build,
    /// `{session: a}`: the profile of the session that the setting at this
    /// index holds. The session works through that session.
    Session(usize),
    /// `{argument: a}`: the profile that the setting at this index names.
    /// The type reads the kernel of its machine in every try.
    Argument(usize),
}

/// The type of a setting.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SettingType {
    /// `string`.
    String,
    /// `int`.
    Int,
    /// `bool`.
    Bool,
    /// `duration`.
    Duration,
    /// `session[...]`: a session, which the table gives as `via` of the
    /// row and not as a value.
    Session,
}

/// A constant of a contract: the default of a setting.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Constant {
    /// A string.
    Str(&'static str),
    /// An int.
    Int(i64),
    /// A bool.
    Bool(bool),
    /// A duration, in nanoseconds.
    Duration(i64),
}

impl Constant {
    /// The constant as a value.
    pub fn value(self) -> Value {
        match self {
            Constant::Str(s) => Value::from_static(s),
            Constant::Int(n) => Value::int(n),
            Constant::Bool(b) => Value::bool(b),
            Constant::Duration(d) => Value::duration(d),
        }
    }
}

/// A setting of a session type, with its default and its limits.
#[derive(Debug)]
pub struct Setting {
    /// The name.
    pub name: &'static str,
    /// The type.
    pub ty: SettingType,
    /// Whether it accepts a sensitive value and keeps it protected.
    pub sensitive: Sensitive,
    /// The value without the setting.
    pub default: Option<Constant>,
    /// The least value of an `int` or a `duration`, in nanoseconds for a
    /// duration.
    pub minimum: Option<i64>,
    /// The greatest value of an `int` or a `duration`.
    pub maximum: Option<i64>,
    /// The strings that a `string` can be, or empty for any.
    pub choices: &'static [&'static str],
}

impl Setting {
    /// Checks a value against the limits of the contract (`RCL4005` at the
    /// value, contracts/README.md). Gives a text for people.
    pub fn check(&self, value: &Value) -> Result<(), Message> {
        let number = match self.ty {
            SettingType::Int => value.as_int(),
            SettingType::Duration => value.as_duration(),
            _ => None,
        };
        if let Some(n) = number {
            if let Some(min) = self.minimum.filter(|&min| n < min) {
                return Err(say!(
                    "the setting {} must be at least {}",
                    public(self.name),
                    self.limit(min)
                ));
            }
            if let Some(max) = self.maximum.filter(|&max| n > max) {
                return Err(say!(
                    "the setting {} must be at most {}",
                    public(self.name),
                    self.limit(max)
                ));
            }
        }
        if !self.choices.is_empty()
            && let Some(s) = value.as_str()
            && !self.choices.contains(&s)
        {
            return Err(say!(
                "the setting {} must be one of {}",
                public(self.name),
                public(self.choices.join(", "))
            ));
        }
        Ok(())
    }

    /// A limit of the contract, for a message.
    fn limit(&self, n: i64) -> Quote {
        match self.ty {
            SettingType::Duration => public(crate::value::notation::write(&Value::duration(n))),
            _ => public(n),
        }
    }
}

/// The bound settings of a session, by the index of the contract: the
/// values that the declaration gives, and the defaults of the others. A
/// setting without a value and without a default is Missing. The setting
/// that holds a session is always Missing: it is `via` of the row.
#[derive(Clone, Debug)]
pub struct Settings {
    values: Vec<Value>,
    /// The highest level of the values.
    level: Level,
}

impl Settings {
    /// The defaults of the contract of `info`.
    pub fn defaults(info: &SessionInfo) -> Settings {
        Settings {
            values: info
                .settings
                .iter()
                .map(|s| s.default.map_or(Value::MISSING, Constant::value))
                .collect(),
            level: Level::Public,
        }
    }

    /// The setting at `index`.
    pub fn get(&self, index: usize) -> &Value {
        &self.values[index]
    }

    /// Sets the setting at `index` to the value of an expression with the
    /// level `level`.
    pub fn set(&mut self, index: usize, value: Value, level: Level) {
        self.values[index] = value;
        self.level = self.level.max(level);
    }

    /// The highest level of the settings.
    pub fn level(&self) -> Level {
        self.level
    }

    /// The text of the setting at `index`, if it is a string.
    pub fn text(&self, index: usize) -> Option<&str> {
        self.values[index].as_str()
    }

    /// Whether a setting is unknown, as in a dry run.
    pub fn has_unknown(&self) -> bool {
        self.values.iter().any(|v| v.kind() == Kind::Unknown)
    }
}

/// What a session works through, as `open` receives it.
#[derive(Clone, Copy)]
pub enum Below<'a> {
    /// Nothing: the type reaches its machine from the machine of the
    /// program, as `ssh` without `via` does.
    None,
    /// The machine of the program: a session of the type `local`.
    Program(&'a dyn Machine),
    /// The connection of another session.
    Open(&'a dyn Connection),
}

impl Below<'_> {
    /// The name of the machine below, if there is one.
    pub fn machine_name(&self) -> Option<&str> {
        match self {
            Below::None => None,
            Below::Program(m) => Some(m.name()),
            Below::Open(c) => Some(c.machine().name()),
        }
    }
}

/// What one try to open a session gives: the name of the machine for
/// events, also for a try that failed, and the connection or the failure.
pub struct Opened {
    /// The name of the machine that the try reached or tried to reach.
    pub machine: String,
    /// The connection, or a failure with a code of sessions.md, section
    /// 6.1, and the outcome `notStarted`.
    pub connection: Result<Arc<dyn Connection>, Failure>,
}

impl Opened {
    /// A try that failed.
    pub fn failed(machine: &str, failure: Failure) -> Opened {
        Opened {
            machine: machine.to_owned(),
            connection: Err(failure),
        }
    }
}

/// What a try to open a session gives on success: the machine and what a
/// session needs that works through this one.
pub trait Connection: Send + Sync {
    /// The machine that the operations work on.
    fn machine(&self) -> &dyn Machine;

    /// For a machine behind a shell, its transport: how a session that
    /// works through this one starts a command there. `sudo` takes it.
    fn transport(&self) -> Option<Arc<dyn Transport>> {
        None
    }

    /// For a connection over SSH, the connection itself: an `ssh` session
    /// whose `via` names this one opens a channel of it.
    fn ssh(&self) -> Option<&crate::host::ssh::Connection> {
        None
    }

    /// Whether the connection has ended. It makes no call to the machine.
    fn lost(&self) -> bool {
        false
    }

    /// Ends the connection, without waiting for the machine. Gives the
    /// message of a failure.
    fn close(&self) -> Result<(), String> {
        Ok(())
    }
}

/// A session type: the facts of its contract and one try to open.
pub trait SessionType: Send + Sync {
    /// The facts of the contract.
    fn info(&self) -> &'static SessionInfo;

    /// One try to reach the machine, with the bound settings, what the
    /// session works through, the limits of the try of the operation that
    /// needs the session, and what the types of the run share. It ends when
    /// the deadline of `watch` passes or the run is canceled. A type keeps
    /// its limit `connectTimeout` itself.
    fn open(
        &self,
        settings: &Settings,
        below: Below<'_>,
        watch: &Watch<'_>,
        means: &Means,
    ) -> Opened;

    /// How long a session with these settings waits for its machine after its
    /// connection was lost, in nanoseconds. `None` for a type without a
    /// connection of its own.
    fn reconnect_timeout(&self, settings: &Settings) -> Option<i64> {
        let _ = settings;
        None
    }
}

/// What the session types of one run share, such as the driver of the SSH
/// connections. A type makes its part at its first opening, so a program
/// holds the code of that part only if it has a session of that type
/// (design/runtime.md, section 10).
#[derive(Default)]
pub struct Means {
    parts: Mutex<Vec<Arc<dyn Any + Send + Sync>>>,
    without: &'static [&'static str],
}

impl Means {
    /// The variables of the environment of the program that the processes of
    /// a session on its machine do not get.
    pub fn without(&self) -> &'static [&'static str] {
        self.without
    }

    /// The part of the type `T`, made by `make` at the first call.
    pub fn part<T: Any + Send + Sync>(&self, make: impl FnOnce() -> T) -> Arc<T> {
        let mut parts = self.parts.lock().unwrap_or_else(PoisonError::into_inner);
        for part in parts.iter() {
            if let Ok(found) = Arc::clone(part).downcast::<T>() {
                return found;
            }
        }
        let made = Arc::new(make());
        parts.push(Arc::clone(&made) as Arc<dyn Any + Send + Sync>);
        made
    }
}

impl std::fmt::Debug for Means {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let parts = self.parts.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("Means")
            .field("parts", &parts.len())
            .finish()
    }
}

/// Who opens the sessions of a run (design/runtime.md, section 13.19).
pub trait Provider: Sync {
    /// One try to open a session of the type `ty`. A session of a type
    /// with the profile `build` is never opened: the engine gives the
    /// machine of the program for it.
    fn open(
        &self,
        ty: &'static dyn SessionType,
        settings: &Settings,
        below: Below<'_>,
        watch: &Watch<'_>,
    ) -> Opened;
}

/// The provider of a program: it calls `open` of the session type. One
/// provider serves one run.
#[derive(Debug, Default)]
pub struct Direct {
    means: Means,
}

impl Direct {
    /// A provider whose sessions on the machine of the program start their
    /// processes without the variables `names` of its environment.
    pub fn without(names: &'static [&'static str]) -> Direct {
        Direct {
            means: Means {
                without: names,
                ..Means::default()
            },
        }
    }
}

impl Provider for Direct {
    fn open(
        &self,
        ty: &'static dyn SessionType,
        settings: &Settings,
        below: Below<'_>,
        watch: &Watch<'_>,
    ) -> Opened {
        ty.open(settings, below, watch, &self.means)
    }
}

/// The failure of a type that cannot work through `below`.
pub(crate) fn unusable(ty: &str, machine: &str) -> Failure {
    Failure::new(
        Code::OPERATION_FAILED,
        Progress::NotStarted,
        say!(
            "a session of the type {} cannot work through the machine {}",
            public(ty),
            public(machine)
        ),
    )
}

pub use crate::op::contract::{SESSION_LOCAL, SESSION_SSH, SESSION_SUDO};

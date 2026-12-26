//! The command line of a scenario (tool.md).
//!
//! A scenario declares its parameters with a name, a type, an optional
//! default and a documentation comment. This module derives the options from
//! that table. A built program calls it with its arguments after the first
//! one. `runcil run` builds a program and executes it, so it has the same
//! command line and help.
//!
//! | Form | Meaning |
//! |---|---|
//! | `--name=value` | The value |
//! | `--name value` | The same. Not for a `bool` parameter |
//! | `--name` | `true`, for a `bool` parameter |
//! | `--name key=value` | One entry of a map. Repeat for more keys |
//! | `--` | Ends the options. What follows is positional |
//!
//! The option of a parameter is its name in lower case with hyphens
//! ([`option_name`]). The primary parameter can also be the positional
//! argument. A parameter of the type `Inventory` has no option of its own:
//! `--inventory` and `--limit` bind it. All errors of the arguments are
//! reported together, and nothing runs.

pub mod case;
mod describe;
pub mod descriptors;
mod help;
pub mod history;
mod hosts;
mod inventory;
pub mod library;
pub mod secrets;
mod signals;

pub use inventory::{Play, Selected, Selection, Var};

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt;

use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use crate::clock::{Clock, SystemClock};
use crate::engine::mode::{DryRun, Mode, Run};
use crate::engine::notified::{self, Notified, Wanted};
use crate::engine::tags::{self, TagOptions};
use crate::engine::{self, Env, Program, RunInfo, Settings};
use crate::event::json::Json;
use crate::event::record::{Recorded, Sources, Start};
use crate::event::report::Report;
use crate::event::text::{Style, Text};
use crate::event::{Both, Event, Held, RunStatus, Sink};
use crate::func::document::{DecodeError, Node, pointer, to_value};
use crate::func::{json, yaml};
use crate::host::Machine;
use crate::message::{Shown, public};
use crate::otlp::{self, Config, Export, Root};
use crate::session::{Direct, Provider};
use crate::terminal::{Terminal, Tty};
use crate::value::{Type, Value, notation};

pub use describe::About;
use describe::describe;
pub use help::help;
use history::{History, Surroundings};

/// The exit statuses of a tool and of a built program.
pub mod exit {
    /// The run succeeded, or the program printed help or its version.
    pub const SUCCESS: i32 = 0;
    /// The scenario ran and failed, or the run was canceled.
    pub const FAILED: i32 = 1;
    /// The command line or the arguments are not valid. Nothing ran.
    pub const USAGE: i32 = 2;
    /// The scenario has errors of syntax or of the check. Nothing ran. A
    /// built program never ends with it.
    pub const CHECK: i32 = 3;
    /// A dry run with `--exit-code` came to its end and found a difference:
    /// a planned operation has `changed: true`.
    pub const DIFFERENT: i32 = 4;
    /// A dry run with `--exit-code` came to its end and cannot say if a
    /// machine differs: work is left, and no planned operation has
    /// `changed: true`.
    pub const CANNOT_SAY: i32 = 5;
    /// The scenario asks for a restart of the machine that runs the program
    /// (`RCL5010`).
    pub const RESTART: i32 = 6;

    /// The status of a run that failed with `code`.
    pub fn failed(code: Option<crate::diag::Code>) -> i32 {
        match code {
            Some(crate::diag::Code::RESTART_NEEDED) => RESTART,
            _ => FAILED,
        }
    }
}

/// The options of a tool after the path of the scenario. A parameter whose
/// option is one of these is the error `RCL2210` of the check.
pub const TOOL_OPTIONS: [&str; 26] = [
    "help",
    "version",
    "args-file",
    "secret-env",
    "secret-file",
    "secret-fd",
    "secrets-fd",
    "dry-run",
    "exit-code",
    "events",
    "progress",
    "otlp",
    "history",
    "no-history",
    "verbose",
    "inventory",
    "limit",
    "forks",
    "max-failures",
    "reconnect-timeout",
    "run-handlers",
    "run-label",
    "tags",
    "skip-tags",
    "list-tags",
    "describe",
];

/// The option, without `--`, with which a program only checks its command
/// line: it binds the arguments, checks the selection of the tags, reports the
/// errors and ends. `runcil run` starts a program with it before it runs a
/// command that gives a secret, because the arguments come first (secrets.md,
/// section 8). It is not for people, so no help names it, and no parameter
/// has an option with a colon.
const CHECK: &str = "runcil:check";

/// The option, without `--`, that takes the place of `--inventory` for an
/// inventory that `runcil` converted. Its value is the number of the descriptor
/// of a regular file, which the check of [`CHECK`] and the run both read. As
/// that one it is in no help.
const CONVERTED: &str = "runcil:inventory";

/// The option, without `--`, that gives the run its id, a UUID in lower case.
/// `runcil run --remote` chooses the id before the program starts (tool.md,
/// section "A run on a remote machine"). As those above it is in no help.
const RUN_ID: &str = "runcil:run";

/// A row of the table of parameters.
#[derive(Clone, Debug)]
pub struct Parameter {
    /// The name, as it is declared.
    pub name: String,
    /// The option, without `--`: [`option_name`] of the name.
    pub option: String,
    /// The type.
    pub ty: Type,
    /// Type name for help, independent of the binding rules.
    pub display_type: String,
    /// The default as the source writes it, or `None` for a required
    /// parameter.
    pub default: Option<String>,
    /// The documentation comment.
    pub doc: Option<String>,
    /// Whether this is the primary parameter.
    pub primary: bool,
    /// Whether this is a secret, of the type `string` or `bytes`. A secret
    /// has no option and no default; the program gets its value from the
    /// sources of secrets.md, section 8.
    pub secret: bool,
    /// Where the value comes from.
    pub origin: Origin,
}

/// Where the value of a parameter of an entry scenario comes from.
///
/// A scenario has parameters of the first two kinds only. The others are
/// for the wrapper of a run over an inventory (inventory.md, section 5.3),
/// which takes the place of the entry scenario.
#[derive(Clone, Debug, Default)]
pub enum Origin {
    /// The command line and the argument file; for a secret, its sources.
    #[default]
    Option,
    /// The file that `--inventory` names, through its reader. A program
    /// has the reader only if its scenario needs it.
    Inventory(&'static dyn OverHosts),
    /// As [`Origin::Option`], or `vars` of each host: a parameter of the
    /// scenario that the wrapper runs. [`Origin::Given`] holds these.
    Host,
    /// The default. The command line does not know the parameter.
    Default,
    /// What the command line and the argument file give to these
    /// parameters, as a map by their names.
    Given(Vec<Parameter>),
    /// The option `--forks`.
    Forks,
    /// The option `--max-failures`.
    MaxFailures,
    /// The name of the user that runs the program.
    User,
    /// An answer on the terminal, or `--secrets-fd`, and no other source. The
    /// documentation comment of the secret is the question.
    Prompt,
    /// The names of the hosts of each play of a playbook, a list of lists.
    Plays,
}

/// The code that only a program with a parameter of the type `Inventory`
/// holds: the reader of inventory files, and what a run through the wrapper
/// needs. Every other program is smaller without it.
pub trait OverHosts: fmt::Debug + Sync {
    /// The hosts, as a value of the type `ty`, `Inventory`, that `limit`
    /// selects from the file at `path` with the content `text`. Without a path,
    /// `text` is an inventory that `runcil` converted.
    fn read(
        &self,
        ty: &Type,
        path: Option<&str>,
        text: &str,
        limit: Option<&str>,
    ) -> Result<(Value, Selection), Vec<ArgError>>;

    /// The parameters that the command line and the sources of secrets
    /// bind: those of the scenario that the wrapper runs take the place of
    /// the parameter that receives them. `None` for a program without a
    /// wrapper.
    fn shown(&self, params: &[Parameter]) -> Option<Vec<Parameter>>;

    /// Binds the option `--forks` or `--max-failures`.
    fn limit(
        &self,
        params: &[Parameter],
        option: &str,
        value: Option<&str>,
        values: &mut [Option<Value>],
    ) -> Result<(), ArgError>;

    /// The arguments of the entry scenario from the values of the
    /// parameters that [`OverHosts::shown`] gives. Those of a program
    /// without a wrapper are the values.
    fn arguments(
        &self,
        params: &[Parameter],
        values: Vec<Option<Value>>,
        hosts: Option<&Selection>,
    ) -> Vec<Option<Value>>;

    /// The parameters of the scenario that the wrapper runs, and the map of
    /// the values that the command line gave them. `None` for a program
    /// without a wrapper.
    fn given<'p, 'v>(
        &self,
        params: &'p [Parameter],
        args: &'v [Option<Value>],
    ) -> Option<(&'p [Parameter], &'v Value)>;

    /// The sink of a run through the wrapper `program` over the selected
    /// hosts, before every other sink. `params` and `given` are what
    /// [`OverHosts::given`] gives.
    fn sink<'a>(
        &self,
        program: &Program,
        params: &'a [Parameter],
        given: Value,
        selection: Selection,
        sink: &'a mut dyn Sink,
    ) -> Box<dyn Sink + 'a>;
}

/// Gives a parameter of the type `Inventory` the reader of inventory files.
/// A program that calls this function holds the code of a run over hosts.
pub fn with_inventory(mut params: Vec<Parameter>) -> Vec<Parameter> {
    for p in &mut params {
        if inventory::binds(&p.ty) {
            p.origin = Origin::Inventory(&hosts::Wrapper);
        }
    }
    params
}

impl Parameter {
    /// A required parameter that is not primary, with the option of its
    /// name.
    pub fn new(name: &str, ty: Type) -> Parameter {
        Parameter {
            name: name.to_owned(),
            option: option_name(name),
            display_type: ty.to_string(),
            ty,
            default: None,
            doc: None,
            primary: false,
            secret: false,
            origin: Origin::Option,
        }
    }

    /// A secret of the type `ty`, `string` or `bytes`.
    pub fn secret(name: &str, ty: Type) -> Parameter {
        Parameter {
            option: String::new(),
            secret: true,
            ..Parameter::new(name, ty)
        }
    }

    /// Whether the parameter has no default and is not a secret.
    pub fn required(&self) -> bool {
        self.default.is_none() && !self.secret
    }

    /// Whether the command line knows the parameter by its name.
    fn named(&self) -> bool {
        matches!(
            self.origin,
            Origin::Option | Origin::Inventory(_) | Origin::Host
        )
    }
}

/// The option of a parameter: its name in lower case with hyphens. A
/// hyphen goes before every upper-case letter that follows a lower-case
/// letter or a digit; an underscore becomes a hyphen.
///
/// `configDir` is `config-dir`, `max_retries` is `max-retries`, `HTTPPort`
/// is `httpport`.
pub fn option_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let mut previous: Option<char> = None;
    for c in name.chars() {
        if c == '_' {
            out.push('-');
        } else {
            if c.is_ascii_uppercase()
                && previous.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
            {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        }
        previous = Some(c);
    }
    out
}

/// An error of the arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgError {
    /// A text for people.
    pub message: String,
}

impl ArgError {
    fn new(message: impl Into<String>) -> ArgError {
        ArgError {
            message: message.into(),
        }
    }
}

impl fmt::Display for ArgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// The labels of a run by their keys (tool.md, section "Labels").
pub type Labels = BTreeMap<String, String>;

/// How many labels a run has at most.
const LABELS: usize = 32;

/// The key and the value that `--run-label` gives. `None` for a text of
/// another form.
fn label(text: &str) -> Option<(&str, &str)> {
    let (key, value) = text.split_once('=')?;
    let in_key = |b: u8| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-' | b'/')
    };
    let good = key.starts_with(|c: char| c.is_ascii_lowercase())
        && key.len() <= 63
        && key.bytes().all(in_key)
        && (1..=256).contains(&value.chars().count())
        && !value.contains(char::is_control);
    good.then_some((key, value))
}

/// The options of the tool that a run uses (tool.md).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    /// `--verbose`: show the output of processes, and long lists whole in the
    /// report of a dry run.
    pub verbose: bool,
    /// `--run-handlers`: the handlers that count as notified.
    pub run_handlers: Wanted,
    /// `--reconnect-timeout`: how long an `ssh` session waits for its machine
    /// after a loss, in nanoseconds.
    pub reconnect: Option<i64>,
    /// `--dry-run`: make a dry run (dry-run.md).
    pub dry_run: bool,
    /// `--exit-code`: a dry run that leaves work ends with
    /// [`exit::DIFFERENT`] or [`exit::CANNOT_SAY`].
    pub exit_code: bool,
    /// `--events`: what the run reports on standard error.
    pub events: Events,
    /// `--progress`: whether the progress is for a terminal.
    pub progress: Progress,
    /// `--otlp`: send the run to a collector of OpenTelemetry (otlp.md).
    pub otlp: bool,
    /// `--history` and `--no-history`: where the record of the run goes.
    pub history: history::Choice,
    /// `--run-label`: values of the caller for the record of the run.
    pub labels: Labels,
    /// The sources that `--secret-env`, `--secret-file` and `--secret-fd`
    /// give, by the index of the secret in the parameters.
    pub secrets: Vec<FromOption>,
    /// `--secrets-fd`: the file descriptor with the values of other secrets.
    pub more_secrets: Option<i32>,
    /// `--inventory` and `--limit`: the selected hosts.
    pub hosts: Option<Selection>,
    /// `--tags` and `--skip-tags`: the selected steps.
    pub tags: TagOptions,
    /// `--runcil:check`: nothing runs after the check of the command line.
    pub check: bool,
    /// `--runcil:run`: the id of the run.
    pub run: Option<String>,
}

/// A source that an option names for the secret with this index.
pub type FromOption = (usize, secrets::Source);

/// The value of `--events`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Events {
    /// `text`: progress for a person. The default.
    #[default]
    Text,
    /// `json`: the event stream of events.md, one JSON object a line.
    Json,
}

/// The value of `--progress`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Progress {
    /// `auto`: as standard error is. The default.
    #[default]
    Auto,
    /// `terminal`: for a terminal, also if standard error is none.
    Terminal,
    /// `lines`: finished lines without escape sequences.
    Lines,
}

impl Progress {
    /// The style of the progress, where `auto` is that of standard error.
    fn style(self, auto: Style) -> Style {
        match self {
            Progress::Auto => auto,
            Progress::Terminal => Style::detect(true, std::env::var_os("NO_COLOR").as_deref()),
            Progress::Lines => Style::default(),
        }
    }
}

/// What the arguments ask for.
#[derive(Clone, Debug, PartialEq)]
pub enum Bound {
    /// A run, with one entry for each parameter: its value, or `None` for
    /// its default, and the options of the tool.
    Run(Vec<Option<Value>>, Box<Options>),
    /// The help text.
    Help,
    /// The program name and runtime version.
    Version,
    /// The tags of the program.
    Tags,
    /// The description of the program.
    Description,
}

/// Whether a value of the type can be written on the command line.
fn on_command_line(ty: &Type) -> bool {
    let scalar = match base(ty) {
        Type::List(element) | Type::Map(element) => base(element),
        value => value,
    };
    matches!(
        scalar,
        Type::Bool | Type::Int | Type::Float | Type::String | Type::Duration | Type::Datetime
    )
}

fn base(ty: &Type) -> &Type {
    match ty {
        Type::Nullable(inner) => base(inner),
        other => other,
    }
}

fn element(ty: &Type) -> Option<&Type> {
    match base(ty) {
        Type::List(e) => Some(e),
        _ => None,
    }
}

/// Reads the text of a value by the rules of `parse[T]` (values.md,
/// section 10.1).
pub fn parse_text(ty: &Type, text: &str) -> Option<Value> {
    crate::func::conversion::parse_scalar(text, base(ty))
}

/// Parse every map entry independently so that a malformed value does
/// not hide a second occurrence of its key.
fn map_option(how: &str, ty: &Type, words: &[String], errors: &mut Vec<ArgError>) -> Value {
    let mut keys = BTreeSet::new();
    let mut entries = Vec::with_capacity(words.len());
    for word in words {
        let Some((key, text)) = word.split_once('=') else {
            report(
                errors,
                format_args!("{how}: expected key=value, got {word:?}"),
            );
            continue;
        };
        let first = keys.insert(key);
        if !first {
            report(
                errors,
                format_args!("{how}: the key {key:?} is given twice"),
            );
        }
        match parse_text(ty, text) {
            Some(value) if first => entries.push((Value::str(key), value)),
            Some(_) => {}
            None => report(
                errors,
                format_args!("{how}: {text:?} for key {key:?} is not a value of the type {ty}"),
            ),
        }
    }
    Value::map(entries).expect("only the first occurrence of a key is inserted")
}

/// The values that the command line gives a parameter, in their order, with
/// how they were given.
#[derive(Default)]
struct Given {
    values: Vec<String>,
    by_option: bool,
    positional: bool,
}

/// A text that the options name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input<'a> {
    /// The file at this path.
    File(&'a str),
    /// Standard input: `--inventory -`.
    Stdin,
    /// The regular file behind this descriptor, from its start.
    Descriptor(i32),
}

/// The value of an option: after `=`, or the next argument.
fn value_of(inline: Option<String>, args: &[String], next: &mut usize) -> Option<String> {
    inline.or_else(|| {
        let value = args.get(*next).cloned();
        *next += usize::from(value.is_some());
        value
    })
}

/// Adds the error `message` to `errors`. It is one function, and not
/// inlined, because every program holds the code of all these errors.
#[inline(never)]
fn report(errors: &mut Vec<ArgError>, message: fmt::Arguments<'_>) {
    errors.push(ArgError::new(message.to_string()));
}

/// Adds the error `what` about the option `name`.
fn wrong(errors: &mut Vec<ArgError>, name: &str, what: &str) {
    report(errors, format_args!("the option --{name} {what}"));
}

/// Adds the error for the secret `name` that something at `at` tries to give.
/// `host` says that it stands in the arguments of a host.
fn no_secret(errors: &mut Vec<ArgError>, at: &str, name: &str, host: bool) {
    let how = if host {
        "in the secrets of the request"
    } else {
        "with --secret-env, --secret-file or --secret-fd"
    };
    report(
        errors,
        format_args!("{at}: {name} is a secret: give it {how}"),
    );
}

/// The unknown options of a command line.
#[derive(Default)]
struct Unknown {
    /// Whether there was one.
    came: bool,
    /// Whether an argument after it was left out as unclear.
    hides_positional: bool,
    /// The place of the argument after the last one, if that had no value.
    next: Option<usize>,
}

impl Unknown {
    /// Reports the option `arg`, which is the argument `at`, counted from 1.
    /// Gives how many arguments after it are its value for certain: a person
    /// gave a secret of `params` like a parameter.
    fn option(
        &mut self,
        params: &[Parameter],
        arg: &str,
        at: usize,
        errors: &mut Vec<ArgError>,
    ) -> usize {
        let (name, alone) = match arg.split_once('=') {
            Some((name, _)) => (name, false),
            None => (arg, true),
        };
        let hidden = self.next == Some(at);
        self.came = true;
        self.next = alone.then_some(at + 1);
        let secret = params
            .iter()
            .find(|p| p.secret && p.named() && spells(name, &p.name));
        if let Some(p) = secret {
            no_secret(errors, name, &p.name, false);
            return usize::from(alone);
        }
        if hidden {
            report(
                errors,
                format_args!("the argument {at} is an unknown option"),
            );
        } else {
            report(errors, format_args!("unknown option {name}"));
        }
        0
    }
}

/// Whether a person can mean the parameter `name` with the option `option`:
/// they differ in hyphens, underscores and case only.
fn spells(option: &str, name: &str) -> bool {
    fn plain(s: &str) -> impl Iterator<Item = u8> {
        s.bytes()
            .filter(|b| !matches!(b, b'-' | b'_'))
            .map(|b| b.to_ascii_lowercase())
    }
    plain(option).eq(plain(name))
}

/// Whether the text is a UUID in lower case, as the id of a run.
fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
        })
}

/// Adds the tags of a list with commas to those that an option gave before.
/// Gives whether the text is such a list: a tag is a symbol of the language
/// (language.md, section 40.1).
fn add_tags(tags: &mut Vec<String>, list: &str) -> bool {
    list.split(',').all(|tag| {
        let symbol = tag.split('-').all(|part| {
            !part.starts_with(|c: char| c.is_ascii_digit())
                && !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        });
        if symbol && let Err(at) = tags.binary_search_by(|t| t.as_str().cmp(tag)) {
            tags.insert(at, tag.to_owned());
        }
        symbol
    })
}

/// Reads the value of `--run-handlers`. `None` for a list with an empty place
/// and for `all` beside another entry.
fn handlers(list: &str) -> Option<Wanted> {
    if list == "all" {
        return Some(Wanted::All);
    }
    let listed: Vec<String> = list.split(',').map(str::to_owned).collect();
    let good = listed
        .iter()
        .all(|entry| !entry.is_empty() && entry != "all");
    good.then_some(Wanted::Listed(listed))
}

/// Binds the arguments of the command line to the parameters.
///
/// `read` reads the files of `--args-file` and `--inventory`. Every error is
/// collected; with an error, nothing runs.
pub fn bind(
    params: &[Parameter],
    argv: &[OsString],
    read: &dyn Fn(Input<'_>) -> std::io::Result<String>,
) -> Result<Bound, Vec<ArgError>> {
    bind_over(params, vec![None; params.len()], None, argv, read)
}

/// [`bind`] for parameters that have the values `values` already. The
/// command line wins over them. `given_text` is the argument file, in JSON, of
/// a host that has no command line.
fn bind_over(
    params: &[Parameter],
    mut values: Vec<Option<Value>>,
    given_text: Option<&str>,
    argv: &[OsString],
    read: &dyn Fn(Input<'_>) -> std::io::Result<String>,
) -> Result<Bound, Vec<ArgError>> {
    let mut errors = Vec::new();
    let mut given: Vec<Given> = params.iter().map(|_| Given::default()).collect();
    let mut positional = Vec::new();
    let mut args_file: Option<String> = None;
    let mut options = Options::default();
    let mut events_given = false;
    let mut progress: Option<Progress> = None;
    let mut history: Option<String> = None;
    let mut no_history = false;
    let mut list_tags = false;
    let mut description = false;
    let inventory = params.iter().position(|p| inventory::binds(&p.ty));
    let over = over_hosts(params);
    let mut hosts: Option<String> = None;
    let mut converted: Option<i32> = None;
    let mut limit: Option<String> = None;
    let primary = params.iter().position(|p| p.primary);

    let args: Vec<String> = argv
        .iter()
        .enumerate()
        .filter_map(|(i, a)| match a.to_str() {
            Some(s) => Some(s.to_owned()),
            None => {
                report(
                    &mut errors,
                    format_args!("the argument {} is not valid UTF-8", i + 1),
                );
                None
            }
        })
        .collect();

    let mut i = 0;
    let mut options_ended = false;
    // An argument after an unknown option can be a value that a person meant
    // for it, and so a secret. No message shows such an argument.
    let mut unknown = Unknown::default();
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        if options_ended || arg == "-" || !arg.starts_with('-') {
            match unknown.came {
                true => unknown.hides_positional = true,
                false => positional.push(arg.clone()),
            }
            continue;
        }
        if arg == "--" {
            options_ended = true;
            continue;
        }
        if arg == "-h" {
            return Ok(Bound::Help);
        }
        let Some(body) = arg.strip_prefix("--") else {
            i += unknown.option(params, arg, i, &mut errors);
            continue;
        };
        let (name, inline) = match body.split_once('=') {
            Some((n, v)) => (n, Some(v.to_owned())),
            None => (body, None),
        };
        // A secret has no option (secrets.md, section 8), and `p.option` of
        // one is empty.
        let param = params
            .iter()
            .position(|p| p.option == name && p.named() && !p.secret && !inventory::binds(&p.ty));
        let Some(index) = param else {
            match name {
                "help" if inline.is_none() => return Ok(Bound::Help),
                "version" if inline.is_none() => return Ok(Bound::Version),
                "verbose" if inline.is_none() => options.verbose = true,
                "otlp" if inline.is_none() => {
                    if options.otlp {
                        wrong(&mut errors, name, "is given twice");
                    }
                    options.otlp = true;
                }
                "dry-run" if inline.is_none() => options.dry_run = true,
                "exit-code" if inline.is_none() => options.exit_code = true,
                CHECK if inline.is_none() => options.check = true,
                "no-history" if inline.is_none() => {
                    if no_history {
                        wrong(&mut errors, name, "is given twice");
                    }
                    no_history = true;
                }
                "describe" if inline.is_none() => {
                    if description {
                        wrong(&mut errors, name, "is given twice");
                    }
                    description = true;
                }
                "list-tags" if inline.is_none() => {
                    if list_tags {
                        wrong(&mut errors, name, "is given twice");
                    }
                    list_tags = true;
                }
                "help" | "version" | "verbose" | "otlp" | "dry-run" | "exit-code"
                | "no-history" | "list-tags" | "describe" => {
                    wrong(&mut errors, name, "takes no value")
                }
                "reconnect-timeout" => {
                    let value = value_of(inline, &args, &mut i);
                    match value
                        .and_then(|v| crate::value::parse_duration(&v))
                        .filter(|d| *d >= 0)
                    {
                        None => wrong(&mut errors, name, "needs a duration such as 15m"),
                        Some(_) if options.reconnect.is_some() => {
                            wrong(&mut errors, name, "is given twice");
                        }
                        time => options.reconnect = time,
                    }
                }
                "run-handlers" => {
                    let value = value_of(inline, &args, &mut i);
                    match value.as_deref().and_then(handlers) {
                        None => wrong(
                            &mut errors,
                            name,
                            "needs all, or names and positions of handlers with commas between them",
                        ),
                        Some(_) if options.run_handlers != Wanted::Nothing => {
                            wrong(&mut errors, name, "is given twice");
                        }
                        Some(wanted) => options.run_handlers = wanted,
                    }
                }
                "run-label" => {
                    let value = value_of(inline, &args, &mut i);
                    match value.as_deref().and_then(label) {
                        None => wrong(
                            &mut errors,
                            name,
                            "needs key=value: a key of at most 63 lower-case letters, digits, \
                             ., _, - and / that starts with a letter, and a value of 1 to 256 \
                             characters without a control character",
                        ),
                        Some((key, _)) if options.labels.contains_key(key) => {
                            let twice = format!("gives the key {key} twice");
                            wrong(&mut errors, name, &twice);
                        }
                        Some(_) if options.labels.len() == LABELS => {
                            wrong(&mut errors, name, "is given more than 32 times");
                        }
                        Some((key, value)) => {
                            options.labels.insert(key.to_owned(), value.to_owned());
                        }
                    }
                }
                "history" => {
                    let value = value_of(inline, &args, &mut i);
                    match value.filter(|v| !v.is_empty()) {
                        None => wrong(&mut errors, name, "needs a path"),
                        Some(_) if history.is_some() => {
                            wrong(&mut errors, name, "is given twice");
                        }
                        Some(path) => history = Some(path),
                    }
                }
                "inventory" | "limit" if inventory.is_some() => {
                    let place = match name {
                        "inventory" => &mut hosts,
                        _ => &mut limit,
                    };
                    match value_of(inline, &args, &mut i) {
                        None => wrong(&mut errors, name, "needs a value"),
                        Some(_) if place.is_some() => {
                            wrong(&mut errors, name, "is given twice");
                        }
                        Some(value) => *place = Some(value),
                    }
                }
                CONVERTED if inventory.is_some() => {
                    let value = value_of(inline, &args, &mut i);
                    match value.and_then(|v| v.parse().ok()).filter(|n| *n > 2) {
                        None => wrong(&mut errors, name, "needs the number of a descriptor"),
                        Some(_) if converted.is_some() => {
                            wrong(&mut errors, name, "is given twice");
                        }
                        number => converted = number,
                    }
                }
                "forks" | "max-failures" if over.is_some() => {
                    let over = over.expect("a run over hosts");
                    let value = value_of(inline, &args, &mut i);
                    let bound = over.limit(params, name, value.as_deref(), &mut values);
                    errors.extend(bound.err());
                }
                "events" => {
                    let value = value_of(inline, &args, &mut i);
                    match value.as_deref() {
                        _ if events_given => {
                            wrong(&mut errors, name, "is given twice");
                        }
                        Some("text") => options.events = Events::Text,
                        Some("json") => options.events = Events::Json,
                        Some(other) => report(
                            &mut errors,
                            format_args!("the option --events takes text or json, not {other:?}"),
                        ),
                        None => wrong(&mut errors, name, "needs a value"),
                    }
                    events_given = true;
                }
                RUN_ID => match value_of(inline, &args, &mut i).filter(|v| is_uuid(v)) {
                    None => wrong(&mut errors, name, "needs a UUID in lower case"),
                    id => options.run = id,
                },
                "progress" => {
                    let value = value_of(inline, &args, &mut i);
                    let form = match value.as_deref() {
                        Some("auto") => Some(Progress::Auto),
                        Some("terminal") => Some(Progress::Terminal),
                        Some("lines") => Some(Progress::Lines),
                        _ => None,
                    };
                    match form {
                        None => wrong(&mut errors, name, "takes auto, terminal or lines"),
                        Some(_) if progress.is_some() => {
                            wrong(&mut errors, name, "is given twice");
                        }
                        form => progress = form,
                    }
                }
                "tags" | "skip-tags" => {
                    let tags = match name {
                        "tags" => &mut options.tags.tags,
                        _ => &mut options.tags.skip_tags,
                    };
                    match value_of(inline, &args, &mut i) {
                        Some(list) if add_tags(tags, &list) => {}
                        Some(list) => report(
                            &mut errors,
                            format_args!(
                                "the option --{name} takes tags with commas between them, not {list:?}"
                            ),
                        ),
                        None => wrong(&mut errors, name, "needs a value"),
                    }
                }
                "secret-env" | "secret-file" | "secret-fd" => {
                    let value = value_of(inline, &args, &mut i);
                    secret_option(params, name, value.as_deref(), &mut options, &mut errors);
                }
                "secrets-fd" => {
                    let value = value_of(inline, &args, &mut i);
                    match value.and_then(|v| secrets::descriptor(&v)) {
                        None => wrong(&mut errors, name, "needs the number of a file descriptor"),
                        Some(_) if options.more_secrets.is_some() => {
                            wrong(&mut errors, name, "is given twice");
                        }
                        number => options.more_secrets = number,
                    }
                }
                "args-file" => {
                    let value = value_of(inline, &args, &mut i);
                    match value {
                        None => wrong(&mut errors, name, "needs a path"),
                        Some(_) if args_file.is_some() => {
                            wrong(&mut errors, name, "is given twice");
                        }
                        Some(path) => args_file = Some(path),
                    }
                }
                _ => i += unknown.option(params, arg, i, &mut errors),
            }
            continue;
        };
        let p = &params[index];
        let is_bool = matches!(base(&p.ty), Type::Bool);
        let value = match inline {
            Some(v) => v,
            None if is_bool => "true".to_owned(),
            None if i < args.len() => {
                i += 1;
                args[i - 1].clone()
            }
            None => {
                wrong(&mut errors, name, "needs a value");
                continue;
            }
        };
        let g = &mut given[index];
        if g.by_option && !matches!(base(&p.ty), Type::List(_) | Type::Map(_)) {
            wrong(&mut errors, name, "is given twice");
            continue;
        }
        g.by_option = true;
        g.values.push(value);
    }

    options.progress = progress.unwrap_or_default();
    // Both are facts of the program, so no argument is bound.
    if description || list_tags {
        return match errors.is_empty() {
            true if description => Ok(Bound::Description),
            true => Ok(Bound::Tags),
            false => Err(errors),
        };
    }
    if history.is_some() && no_history {
        report(
            &mut errors,
            format_args!("the options --history and --no-history exclude each other"),
        );
    }
    options.history = match history {
        Some(dir) => history::Choice::Directory(dir),
        None if no_history => history::Choice::Off,
        None => history::Choice::Default,
    };
    if options.exit_code && !options.dry_run {
        report(
            &mut errors,
            format_args!("the option --exit-code needs --dry-run"),
        );
    }

    if !positional.is_empty() {
        match primary {
            None => report(
                &mut errors,
                format_args!(
                    "unexpected argument {:?}: the scenario has no primary parameter",
                    positional[0]
                ),
            ),
            Some(index) => {
                let p = &params[index];
                let g = &mut given[index];
                if g.by_option {
                    report(
                        &mut errors,
                        format_args!(
                            "{} is given both as --{} and as a positional argument",
                            p.name, p.option
                        ),
                    );
                } else if element(&p.ty).is_none() && positional.len() > 1 {
                    report(
                        &mut errors,
                        format_args!(
                            "unexpected argument {:?}: {} takes one value",
                            positional[1], p.name
                        ),
                    );
                    g.positional = true;
                } else {
                    g.positional = true;
                    g.values = positional;
                }
            }
        }
    }

    if let (Some(index), true) = (primary, unknown.hides_positional) {
        // Perhaps it is there, so it is not reported as missing.
        given[index].positional = true;
    }

    if hosts.is_some() && converted.is_some() {
        wrong(&mut errors, CONVERTED, "takes the place of --inventory");
    }
    let file = match (hosts.as_deref(), converted) {
        (Some("-"), _) => Some(Input::Stdin),
        (Some(path), _) => Some(Input::File(path)),
        (None, number) => number.map(Input::Descriptor),
    };
    let hosts_given = file.is_some();
    if let (Some(index), Some(file)) = (inventory, file) {
        match read_inventory(&params[index], file, limit.as_deref(), read) {
            Ok((value, selection)) => {
                values[index] = Some(value);
                options.hosts = Some(selection);
            }
            Err(e) => errors.extend(e),
        }
    } else if limit.is_some() {
        report(
            &mut errors,
            format_args!("the option --limit needs --inventory"),
        );
    }
    // Whether the argument file gives the parameter, with an error or not.
    let mut in_file = vec![false; params.len()];
    let document = match (&args_file, given_text) {
        (Some(path), _) => Some(read_args_file(params, path, read)),
        (None, Some(text)) => Some(args_document(params, None, text)),
        (None, None) => None,
    };
    if let Some(document) = document {
        match document {
            Ok((file, wrong)) => {
                for (index, value) in file {
                    in_file[index] = true;
                    values[index] = value;
                }
                errors.extend(wrong);
            }
            Err(e) => {
                // Nobody knows what the file gives. It never gives hosts.
                in_file.fill(true);
                if let Some(index) = inventory {
                    in_file[index] = false;
                }
                errors.push(e);
            }
        }
    }

    for (index, (p, g)) in params.iter().zip(&given).enumerate() {
        if g.values.is_empty() {
            continue;
        }
        let how = if g.positional {
            format!("the argument of {}", p.name)
        } else {
            format!("--{}", p.option)
        };
        if inventory == Some(index) {
            report(
                &mut errors,
                format_args!(
                    "{how}: --inventory gives the parameter {} its hosts",
                    p.name
                ),
            );
            continue;
        }
        if !on_command_line(&p.ty) {
            report(
                &mut errors,
                format_args!(
                    "{how}: a value of the type {} is given through the argument file",
                    p.ty
                ),
            );
            continue;
        }
        let value = match base(&p.ty) {
            Type::Map(ty) => map_option(&how, ty, &g.values, &mut errors),
            Type::List(e) => {
                let mut items = Vec::with_capacity(g.values.len());
                for text in &g.values {
                    match parse_text(e, text) {
                        Some(v) => items.push(v),
                        None => report(
                            &mut errors,
                            format_args!("{how}: {text:?} is not a value of the type {e}"),
                        ),
                    }
                }
                Value::list(items)
            }
            _ => match parse_text(&p.ty, &g.values[0]) {
                Some(v) => v,
                None => {
                    report(
                        &mut errors,
                        format_args!(
                            "{how}: {:?} is not a value of the type {}",
                            g.values[0], p.ty
                        ),
                    );
                    continue;
                }
            },
        };
        // An option or a positional argument wins over the file, as a whole.
        values[index] = Some(value);
    }

    // A parameter that the command line or the argument file gave, with an
    // error or not, is not reported again as missing.
    for (index, ((p, v), g)) in params.iter().zip(&values).zip(&given).enumerate() {
        let hosts_given = inventory == Some(index) && hosts_given;
        if matches!(p.origin, Origin::Option | Origin::Inventory(_))
            && v.is_none()
            && p.required()
            && !g.by_option
            && !g.positional
            && !in_file[index]
            && !hosts_given
        {
            let how = if inventory == Some(index) {
                ": give it with --inventory".to_owned()
            } else if given_text.is_some() {
                String::new()
            } else if p.primary {
                format!(": give it with --{} or the positional argument", p.option)
            } else {
                format!(": give it with --{}", p.option)
            };
            report(
                &mut errors,
                format_args!("the parameter {} is required{how}", p.name),
            );
        }
    }

    if errors.is_empty() {
        Ok(Bound::Run(values, Box::new(options)))
    } else {
        Err(errors)
    }
}

/// Reads the inventory and gives the hosts that `limit` selects.
fn read_inventory(
    param: &Parameter,
    file: Input<'_>,
    limit: Option<&str>,
    read: &dyn Fn(Input<'_>) -> std::io::Result<String>,
) -> Result<(Value, Selection), Vec<ArgError>> {
    let Origin::Inventory(hosts) = param.origin else {
        return Err(vec![ArgError::new(
            "the option --inventory is not supported: the program was built without the \
             reader of inventory files",
        )]);
    };
    let path = match file {
        Input::File(path) => Some(path),
        Input::Stdin => Some("-"),
        Input::Descriptor(_) => None,
    };
    let text = read(file).map_err(|e| {
        let name = path.unwrap_or("that runcil converted");
        vec![ArgError::new(format!(
            "the inventory {name} cannot be read: {e}"
        ))]
    })?;
    hosts.read(&param.ty, path, &text, limit)
}

/// Takes `--secret-env`, `--secret-file` or `--secret-fd` with its value
/// `name=source`.
fn secret_option(
    params: &[Parameter],
    option: &str,
    value: Option<&str>,
    options: &mut Options,
    errors: &mut Vec<ArgError>,
) {
    let Some((name, text)) = value.and_then(|v| v.split_once('=')) else {
        report(
            errors,
            format_args!("the option --{option} needs a value name=source"),
        );
        return;
    };
    let Some(index) = params
        .iter()
        .position(|p| p.secret && p.named() && p.name == name)
    else {
        report(
            errors,
            format_args!("--{option}: the scenario has no secret {name:?}"),
        );
        return;
    };
    if options.secrets.iter().any(|(i, _)| *i == index) {
        report(
            errors,
            format_args!("--{option}: the secret {name} is given twice"),
        );
        return;
    }
    match secrets::Source::of(option, text) {
        Ok(source) => options.secrets.push((index, source)),
        Err(e) => report(errors, format_args!("--{option}: {e}")),
    }
}

/// The parameters that an argument file names, by their index. One whose
/// value has an error has no value here.
type FileArgs = Vec<(usize, Option<Value>)>;

/// Reads the argument file: YAML, or JSON if the name ends in `.json`. Gives
/// what it holds with the errors of its entries, or the error of the file as
/// a whole.
fn read_args_file(
    params: &[Parameter],
    path: &str,
    read: &dyn Fn(Input<'_>) -> std::io::Result<String>,
) -> Result<(FileArgs, Vec<ArgError>), ArgError> {
    let text = read(Input::File(path))
        .map_err(|e| ArgError::new(format!("the argument file {path} cannot be read: {e}")))?;
    args_document(params, Some(path), &text)
}

/// The arguments in the text of the argument file at the path `file`, or in
/// that of a host, which is JSON.
fn args_document(
    params: &[Parameter],
    file: Option<&str>,
    text: &str,
) -> Result<(FileArgs, Vec<ArgError>), ArgError> {
    let what = match file {
        Some(path) => format!("the argument file {path}"),
        None => "the arguments".to_owned(),
    };
    let fail = |e: DecodeError| ArgError::new(format!("{what}: {} {e}", e.code));
    if text.trim().is_empty() {
        return Ok(Default::default());
    }
    let doc = if file.is_none_or(|path| path.ends_with(".json")) {
        json::parse(text)
    } else {
        yaml::parse(text)
    }
    .map_err(fail)?;
    let members = match doc {
        Node::Object(members) => members,
        Node::Null => return Ok(Default::default()),
        Node::Plain(ref text) if text.is_empty() => return Ok(Default::default()),
        _ => {
            return Err(ArgError::new(format!(
                "{what}: the document is not an object of arguments"
            )));
        }
    };
    let mut errors = Vec::new();
    let mut out = Vec::new();
    // A key appears once: both readers reject a key that appears twice.
    for (key, node) in members.iter() {
        let at = pointer("", key);
        let Some(index) = params.iter().position(|p| p.named() && p.name == **key) else {
            report(
                &mut errors,
                format_args!("{what}: {at}: the scenario has no parameter {key:?}"),
            );
            continue;
        };
        if params[index].secret {
            let at = format!("{what}: {at}");
            no_secret(&mut errors, &at, key, file.is_none());
            continue;
        }
        if inventory::binds(&params[index].ty) {
            report(
                &mut errors,
                format_args!(
                    "{what}: {at}: --inventory gives the parameter {key} \
                 its hosts, and an argument file never does"
                ),
            );
            continue;
        }
        let value = to_value(node, &params[index].ty, &at);
        out.push((index, value.map_err(|e| errors.push(fail(e))).ok()));
    }
    Ok((out, errors))
}

/// Reads a file, standard input or an open file.
fn read_input(input: Input<'_>) -> std::io::Result<String> {
    match input {
        Input::Descriptor(number) => {
            let file = descriptors::take(number)?;
            // Another program that got the descriptor moved the position of
            // the file, so it is not used.
            let mut bytes = vec![0; file.metadata()?.len() as usize];
            file.read_exact_at(&mut bytes, 0)?;
            String::from_utf8(bytes)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        }
        Input::File(path) => std::fs::read_to_string(path),
        Input::Stdin => std::io::read_to_string(std::io::stdin().lock()),
    }
}

/// Binds arguments or prints help, the version, the tags `tags` of the
/// program or errors. Gives the arguments and the options for a run, or the
/// exit status if nothing runs.
pub fn arguments(
    about: &About<'_>,
    argv: &[OsString],
    stdout: &mut dyn std::io::Write,
    stderr: &mut dyn std::io::Write,
) -> Result<(Vec<Option<Value>>, Options), i32> {
    let bound = bind(about.params, argv, &read_input);
    settle(about, bound, stdout, stderr)
}

/// Prints what a command line gave instead of a run: help, the version, the
/// tags, the description or errors.
fn settle(
    about: &About<'_>,
    bound: Result<Bound, Vec<ArgError>>,
    stdout: &mut dyn std::io::Write,
    stderr: &mut dyn std::io::Write,
) -> Result<(Vec<Option<Value>>, Options), i32> {
    let program = about.program;
    let mut print = |text: &str| {
        Err(match put(stdout, text) {
            Ok(()) => exit::SUCCESS,
            Err(e) => {
                let _ = writeln!(stderr, "{program}: standard output cannot be written: {e}");
                exit::FAILED
            }
        })
    };
    match bound {
        Ok(Bound::Run(values, options)) => Ok((values, *options)),
        Ok(Bound::Version) => {
            let version = env!("CARGO_PKG_VERSION");
            print(&format!("{program} (Runcil runtime {version})\n"))
        }
        Ok(Bound::Help) => print(&help(program, about.params)),
        Ok(Bound::Description) => print(&describe(about, &|_| true)),
        Ok(Bound::Tags) => {
            let lines: String = about.tags.iter().map(|tag| format!("{tag}\n")).collect();
            print(&lines)
        }
        Err(errors) => {
            for e in &errors {
                let _ = writeln!(stderr, "{program}: {e}");
            }
            let _ = writeln!(stderr, "Run {program} --help for the options.");
            Err(exit::USAGE)
        }
    }
}

/// Writes `text` to standard output. Nobody reads a pipe whose reader has
/// ended, so such an output is no error (tool.md, section "Cancellation").
fn put(stdout: &mut dyn Write, text: &str) -> std::io::Result<()> {
    let written = stdout.write_all(text.as_bytes());
    match written.and_then(|()| stdout.flush()) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

/// Runs the entry scenario of a program from its command line: binds the
/// arguments, runs with progress for a person on standard error, and writes
/// the output as JSON on standard output. Gives the exit status.
///
/// Every built program ends here. A signal cancels the run (tool.md,
/// "Cancellation"), and the program exits when every process that it
/// ended is gone. A run whose outputs nobody reads any more goes on. The run
/// writes its record, which names the files
/// `sources`. `machine` is the machine of the program:
/// [`Local`](crate::host::local::Local), or [`Unused`](crate::host::Unused)
/// if no operation of the program uses a machine.
pub fn main(
    program_name: &str,
    program: &Program,
    sources: &Sources,
    params: &[Parameter],
    argv: &[OsString],
    machine: &dyn Machine,
) -> i32 {
    let closed = descriptors::fill();
    signals::ignore_closed_pipes();
    // A program of the test variant of a pack that a conformance harness
    // starts works on no real machine (conformance/README.md, "Built
    // programs").
    #[cfg(feature = "world")]
    if let Some(value) = std::env::var_os(crate::world::ENV) {
        return crate::world::with(program_name, &value, |world| {
            let local = world.machine("local");
            run_on(
                world.clock(),
                &world.terminal(),
                &|_| {},
                program_name,
                program,
                params,
                argv,
                &local,
                world,
                &world.secrets(),
                &sources.entry,
                // The run of a case changes no machine, so it has no record.
                None,
                &mut std::io::stdout(),
                &mut std::io::stderr(),
                Style::for_stderr(),
            )
        });
    }
    let clock = SystemClock::new();
    let mut stderr = std::io::stderr();
    // The signals keep their default action while the arguments are read,
    // so a signal still ends a program that waits for a file of arguments.
    let status = run_on(
        &clock,
        &Tty::controlling(),
        &|options| {
            scrub_environment(options);
            signals::watch(clock.canceler());
        },
        program_name,
        program,
        params,
        argv,
        machine,
        &Direct::default(),
        &secrets::System::new(closed),
        &sources.entry,
        Some(History {
            surroundings: &Surroundings::system(),
            sources,
        }),
        &mut std::io::stdout(),
        &mut stderr,
        Style::for_stderr(),
    );
    clock.finish();
    status
}

/// Removes the variables `RUNCIL_SECRET_…`, those that `--secret-env`
/// names, and with `--otlp` those with the headers for the collector from the
/// environment of the program once they are read, so that no process inherits
/// them (operations.md, section 3.2; otlp.md, section 1). The program has one
/// thread here.
fn scrub_environment(options: &Options) {
    let gave =
        |name: &OsStr| {
            let private = options.otlp && otlp::PRIVATE.iter().any(|private| name == *private);
            private || options.secrets.iter()
            .any(|(_, source)| matches!(source, secrets::Source::Env(var) if name == var.as_str()))
        };
    let names: Vec<OsString> = std::env::vars_os()
        .map(|(name, _)| name)
        .filter(|name| {
            name.as_encoded_bytes()
                .starts_with(secrets::ENV_PREFIX.as_bytes())
                || gave(name)
        })
        .collect();
    for name in names {
        // SAFETY: `main` calls this before it starts the signal thread,
        // while the program has one thread, so nothing reads the
        // environment at the same time.
        unsafe { std::env::remove_var(&name) };
    }
}

/// [`main`] with the machine, the sources of secrets, the outputs and the
/// style of the progress given, for tests and for hosts that embed a
/// program. The sessions are those of a program: [`Direct`] opens them. It
/// writes no record of the run.
///
/// It does not change the environment of the process, which belongs to the
/// host.
#[allow(clippy::too_many_arguments)] // One parameter for each thing a host replaces.
pub fn run_with(
    program_name: &str,
    program: &Program,
    params: &[Parameter],
    argv: &[OsString],
    target: &dyn Machine,
    outside: &dyn secrets::Outside,
    stdout: &mut dyn Write,
    stderr: &mut (dyn Write + Send),
    style: Style,
) -> i32 {
    let clock = SystemClock::new();
    // An argument can have this text as its value. Then only sudo misses the
    // variables, without a need.
    let without = private(argv.iter().any(|arg| arg == "--otlp"));
    let status = run_on(
        &clock,
        &Tty::controlling(),
        &|_| {},
        program_name,
        program,
        params,
        argv,
        target,
        &Direct::without(without),
        outside,
        program_name,
        None,
        stdout,
        stderr,
        style,
    );
    clock.finish();
    status
}

/// Binds the arguments, obtains the secrets, calls `bound` with the sources
/// that the options name, and runs. `main` removes the variables of secrets
/// from its environment and starts the signal thread in `bound`: the program
/// still has one thread there.
#[allow(clippy::too_many_arguments)] // The parameters of run_with, the clock, the terminal, the provider of sessions and `bound`.
fn run_on(
    clock: &dyn Clock,
    terminal: &dyn Terminal,
    bound: &dyn Fn(&Options),
    program_name: &str,
    program: &Program,
    params: &[Parameter],
    argv: &[OsString],
    target: &dyn Machine,
    provider: &dyn Provider,
    outside: &dyn secrets::Outside,
    entry: &str,
    history: Option<History<'_>>,
    stdout: &mut dyn Write,
    stderr: &mut (dyn Write + Send),
    style: Style,
) -> i32 {
    let shown = over_hosts(params).and_then(|over| over.shown(params));
    let shown = shown.as_deref().unwrap_or(params);
    let unknown = Sources::default();
    let about = About {
        program: program_name,
        params: shown,
        tags: tag_names(program),
        sources: history.as_ref().map_or(&unknown, |h| h.sources),
    };
    let bound_to = arguments(&about, argv, stdout, stderr);
    let (args, options) = match bound_to {
        Ok(bound) => bound,
        Err(status) => return status,
    };
    let mut usage = |errors: Vec<ArgError>| {
        for e in &errors {
            let _ = writeln!(stderr, "{program_name}: {e}");
        }
        exit::USAGE
    };
    let Chosen {
        selected,
        notified,
        otlp,
    } = match choose(program, &options) {
        Ok(chosen) => chosen,
        Err(errors) => return usage(errors),
    };
    if options.check {
        return exit::SUCCESS;
    }
    let args = match with_secrets(params, shown, args, &options, outside) {
        Ok(args) => args,
        Err(errors) => return usage(errors),
    };
    bound(&options);
    let output = Output {
        program_name,
        target,
        provider,
        terminal,
        stdout,
        stderr,
        style: options.progress.style(style),
        written: Written::Json,
        entry: entry.to_owned(),
        otlp,
    };
    let programs = (program, selected.as_ref(), notified);
    run_bound(clock, programs, params, args, options, history, output)
}

/// What the options of a run choose: its steps, the handlers that count as
/// notified, and where it goes with `--otlp`.
struct Chosen {
    selected: Option<tags::Selected>,
    notified: Notified,
    otlp: Option<Config>,
}

/// Finds what `options` choose in `program`. An error is one of the command
/// line.
fn choose(program: &Program, options: &Options) -> Result<Chosen, Vec<ArgError>> {
    let wrong = |e: &dyn fmt::Display| vec![ArgError::new(e.to_string())];
    let notified = notified::find(program, &options.run_handlers).map_err(|e| wrong(&e))?;
    let selected = tags::select(program, &options.tags, &notified).map_err(|e| wrong(&e))?;
    Ok(Chosen {
        selected,
        notified,
        otlp: export(options)?,
    })
}

/// Where the run goes with `--otlp`. An error is one of the command line.
fn export(options: &Options) -> Result<Option<Config>, Vec<ArgError>> {
    if !options.otlp {
        return Ok(None);
    }
    let config = Config::of_environment();
    config
        .map(Some)
        .map_err(|errors| errors.into_iter().map(ArgError::new).collect())
}

/// The names of the tags of a program.
fn tag_names(program: &Program) -> &[String] {
    tags::program_tags(program).map_or(&[], |t| &t.names)
}

/// The arguments of the entry scenario from the values `args` of the
/// parameters `shown` that the command line binds. Obtains the secrets.
fn with_secrets(
    params: &[Parameter],
    shown: &[Parameter],
    mut args: Vec<Option<Value>>,
    options: &Options,
    outside: &dyn secrets::Outside,
) -> Result<Vec<Option<Value>>, Vec<ArgError>> {
    for (index, value) in secrets::obtain(shown, &options.secrets, options.more_secrets, outside)? {
        args[index] = Some(value);
    }
    Ok(match over_hosts(params) {
        Some(over) => over.arguments(params, args, options.hosts.as_ref()),
        None => args,
    })
}

/// How a run writes the output of the entry scenario on standard output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Written {
    /// As JSON, and nothing in a dry run, whose report is in the events: the
    /// form of a library.
    Alone,
    /// As JSON, as `json(output)` gives it: the form of a built program.
    Json,
    /// In the notation of values.md, section 16, which keeps the type of
    /// every value: the form of a program of cases.
    Notation,
}

/// Where a run goes after its arguments are bound: the name of the
/// program for messages, the machine, the provider of sessions, the
/// terminal, the outputs, the style of the progress and the form of the
/// output.
struct Output<'a> {
    program_name: &'a str,
    target: &'a dyn Machine,
    provider: &'a dyn Provider,
    terminal: &'a dyn Terminal,
    stdout: &'a mut dyn Write,
    stderr: &'a mut (dyn Write + Send),
    style: Style,
    written: Written,
    /// The path of the entry file, or another name of the program.
    entry: String,
    /// Where the run goes besides its report.
    otlp: Option<Config>,
}

/// Runs the entry scenario with bound arguments, reports it on standard
/// error, and writes its output. `selected` takes the place of `program` in
/// a run with a selection, and the handlers count as notified. `history` is what the record of the run needs, if
/// the run can have one. Gives the exit status.
fn run_bound(
    clock: &dyn Clock,
    (program, selected, run_handlers): (&Program, Option<&tags::Selected>, Notified),
    params: &[Parameter],
    args: Vec<Option<Value>>,
    options: Options,
    history: Option<History<'_>>,
    out: Output<'_>,
) -> i32 {
    let Output {
        program_name,
        target,
        provider,
        terminal,
        stdout,
        stderr,
        style,
        written,
        entry,
        otlp,
    } = out;
    // The run starts here (tool.md, "The record of a run").
    let run = match options.run {
        Some(ref id) => Ok(RunInfo::with_id(clock, id.clone())),
        None => RunInfo::start(clock),
    };
    let run = match run {
        Ok(run) => run,
        Err(e) => {
            let _ = writeln!(stderr, "{program_name}: cannot make the id of the run: {e}");
            return exit::FAILED;
        }
    };
    let mut text;
    let mut stream;
    let mut sink: &mut dyn Sink = match options.events {
        Events::Text => {
            text = Text::new(stderr, style).verbose(options.verbose);
            &mut text
        }
        Events::Json => {
            stream = Json::new(stderr)
                .verbose(options.verbose)
                .tags(options.tags.clone());
            &mut stream
        }
    };
    // A dry run of a tool reports on standard output what a run would do
    // (tool.md, section "Dry run"). A program of cases writes the output of
    // the scenario there, for the case to compare.
    let mut report = (options.dry_run && written == Written::Json)
        .then(|| Report::new(&options.tags).verbose(options.verbose));
    let without = private(otlp.is_some());
    // The record is outside of the export: it has the end of the run at once,
    // and not after the last wait for the collector, and the collector gets
    // what goes wrong with the record.
    let mut exported;
    if let Some(config) = otlp {
        let root = Root {
            run: &run,
            entry: &entry,
            dry_run: options.dry_run,
            tags: &options.tags,
            labels: &options.labels,
        };
        exported = Export::start(sink, clock, config, &root);
        sink = &mut exported;
    }
    let mut recorded;
    let mut warnings = Vec::new();
    if let Some(history) = history.filter(|_| !options.dry_run)
        && let Some((dir, days)) = place(history.surroundings, &options.history, &mut warnings)
    {
        let given = given(params, &args);
        let start = Start {
            run: &run,
            sources: history.sources,
            args: &given,
            tags: &options.tags,
            labels: &options.labels,
            user: &history.surroundings.user_name(),
            machine: &history::machine_name(),
        };
        recorded = Recorded::start(sink, &dir, days, &start, &mut warnings);
        sink = &mut recorded;
    }
    let time = run.started;
    let selection = selected.and_then(|s| s.warning.as_ref());
    for message in warnings.iter().chain(selection) {
        sink.event(&Event::Warning { time, message });
    }
    let program = selected.map_or(program, |s| &s.program);
    let settings = Settings {
        run_handlers,
        reconnect: options.reconnect,
        without,
        ..Settings::default()
    };
    let mode: &dyn Mode = if options.dry_run { &DryRun } else { &Run };
    let mut held = Held::new(sink);
    let mut both;
    let sink: &mut dyn Sink = match &mut report {
        Some(report) => {
            both = Both(&mut held, report);
            &mut both
        }
        None => &mut held,
    };
    let result = {
        let mut hosts;
        let sink: &mut dyn Sink = match (options.hosts, over_hosts(params)) {
            (Some(selection), Some(over))
                if let Some((rows, given)) = over.given(params, &args) =>
            {
                hosts = over.sink(program, rows, given.clone(), selection, sink);
                &mut *hosts
            }
            _ => sink,
        };
        run_beating(
            program, args, clock, terminal, sink, mode, target, provider, settings, run,
        )
    };
    // The report takes the place of the output.
    let (what, text) = match report {
        Some(report) => ("the report of the dry run", Some(report.finish())),
        None => {
            let kept = !(options.dry_run && written == Written::Alone);
            let output = result.output.as_ref().filter(|_| kept);
            let line = output.map(|output| match written {
                Written::Json | Written::Alone => json::encode(output),
                Written::Notation => notation::write(output),
            });
            ("the output", line.map(|line| line + "\n"))
        }
    };
    let lost = text.and_then(|text| put(stdout, &text).err());
    let lost = lost.map(|e| Shown::from(public(format!("{what} cannot be written: {e}"))));
    // The error of a run over hosts is that of a host.
    let failed = exit::failed(held.code());
    held.release(lost.as_ref());
    match result.status {
        _ if lost.is_some() => exit::FAILED,
        RunStatus::Success => match result.left {
            Some(left) if options.exit_code && left.changed > 0 => exit::DIFFERENT,
            Some(left) if options.exit_code && left.any() => exit::CANNOT_SAY,
            _ => exit::SUCCESS,
        },
        RunStatus::Failed => failed,
    }
}

/// The variables with the headers for the collector, which no process of a
/// run with `--otlp` gets (otlp.md, section 1).
fn private(otlp: bool) -> &'static [&'static str] {
    if otlp { &otlp::PRIVATE } else { &[] }
}

/// The code of a run over hosts, if the program holds it.
fn over_hosts(params: &[Parameter]) -> Option<&'static dyn OverHosts> {
    params.iter().find_map(|p| match p.origin {
        Origin::Inventory(hosts) => Some(hosts),
        _ => None,
    })
}

/// The values that the command line gave, for the record of the run. A
/// secret is not one of them, and neither is a parameter of the wrapper of
/// a run over an inventory.
fn given<'a>(params: &'a [Parameter], args: &'a [Option<Value>]) -> Vec<(&'a str, &'a Value)> {
    let wrapped = over_hosts(params).and_then(|over| over.given(params, args));
    if let Some(given) = wrapped.and_then(|(_, v)| v.as_map()) {
        return given.iter().collect();
    }
    let rows = params.iter().zip(args).filter(|(p, _)| !p.secret);
    rows.filter_map(|(p, value)| Some((p.name.as_str(), value.as_ref()?)))
        .collect()
}

/// The directory of the record of a run and the days that old records are
/// kept, or `None` for a run without a record. Adds what is wrong with the
/// environment to `warnings`.
fn place(
    surroundings: &Surroundings,
    choice: &history::Choice,
    warnings: &mut Vec<Shown>,
) -> Option<(PathBuf, u64)> {
    // The message is about the environment of the program, not about a value
    // of the scenario.
    let mut warn = |message: String| warnings.push(Shown::from(public(message)));
    let dir = match surroundings.directory(choice) {
        Ok(dir) => dir?,
        Err(message) => {
            warn(message);
            return None;
        }
    };
    let days = surroundings.days().unwrap_or_else(|message| {
        warn(message);
        0
    });
    Some((dir, days))
}

/// A sink behind the one lock of the events of a run (design/runtime.md,
/// section 7).
struct Locked<'a, 's>(&'a Mutex<&'s mut dyn Sink>);

impl Sink for Locked<'_, '_> {
    fn event(&mut self, event: &Event<'_>) {
        lock(self.0).event(event);
    }

    fn wants_output(&self) -> bool {
        lock(self.0).wants_output()
    }

    fn beat(&mut self, now: crate::clock::Timestamp) {
        lock(self.0).beat(now);
    }
}

fn lock<'a, 's>(sink: &'a Mutex<&'s mut dyn Sink>) -> std::sync::MutexGuard<'a, &'s mut dyn Sink> {
    // A sink that panicked has written nothing that a later event spoils.
    sink.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Runs the entry scenario with `sink`, and gives the sink the time about
/// once a second from a second thread while the run goes on, so that the
/// progress can report a step that runs long.
#[allow(clippy::too_many_arguments)] // The parts of the environment of a run.
fn run_beating(
    program: &Program,
    args: Vec<Option<Value>>,
    clock: &dyn Clock,
    terminal: &dyn Terminal,
    sink: &mut dyn Sink,
    mode: &dyn Mode,
    target: &dyn Machine,
    provider: &dyn Provider,
    settings: Settings,
    run: RunInfo,
) -> engine::RunResult {
    let shared = Mutex::new(sink);
    std::thread::scope(|scope| {
        let (stop, stopped) = mpsc::channel::<()>();
        let shared = &shared;
        scope.spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_secs(1))
            {
                Locked(shared).beat(clock.now());
            }
        });
        let mut env = Env {
            clock,
            sink: &mut Locked(shared),
            mode,
            target,
            provider,
            settings,
            terminal,
            run,
        };
        let result = engine::run(program, &mut env, args);
        drop(stop);
        result
    })
}

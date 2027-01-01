//! One case of a program of cases (conformance/README.md, "Starting a
//! case").
//!
//! The conformance harness builds all cases of a file into one program, one
//! entry scenario for each case, and starts the program once for each case.
//! The command line holds options, such as `--events json` or
//! `--inventory=hosts.yaml`. Standard input holds one JSON object and then
//! ends:
//!
//! ```json
//! {"case": 1, "args": {"data": {"$bytes": "AAE="}, "wait": {"$duration": "5s"}}}
//! ```
//!
//! `case` is the number of the case, from 0. `args` holds the arguments by
//! the names of the parameters, in the notation of values.md, section 16.
//! An option of a parameter wins over them, as it does over an argument
//! file.
//! After a run that succeeded, standard output holds the output of the
//! scenario in the same notation on one line. A request that cannot be
//! read, a case that the program does not have, and arguments that do not
//! bind give the exit status 2 and a message on standard error.
//!
//! A secret is never an argument. The program obtains the secrets of the
//! case as a run does, from its environment or the terminal. The run of a
//! case writes a record (tool.md, "The record of a run") only if the command
//! line has `--history`: a harness starts hundreds of them, and none is a
//! run that a person asked for.

use std::ffi::OsString;
use std::io::{Read, Write};

use super::history::{Choice, History, Surroundings};
use super::{
    About, ArgError, Bound, Input, Options, Output, Parameter, Written, bind, bind_over,
    descriptors, exit, export, over_hosts, read_input, run_bound, scrub_environment, secrets,
    settle, signals, tag_names, with_inventory, with_secrets,
};
use crate::clock::{Clock, SystemClock};
use crate::engine::{Program, notified, tags};
use crate::event::record::Sources;
use crate::event::text::Style;
use crate::host::Machine;
use crate::host::local::Local;
use crate::session::Direct;
use crate::terminal::Tty;
use crate::value::json::{self, Json};
use crate::value::{Kind, Type, Value, notation};

/// What standard input asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// The number of the case, from 0.
    pub case: usize,
    /// The arguments by the names of the parameters, in the order of the
    /// input, each in the notation of values.md, section 16.
    pub args: Vec<(String, Json)>,
}

/// Reads the request of standard input: an object with exactly the keys
/// `case`, an integer from 0, and `args`, an object.
pub fn read_request(text: &str) -> Result<Request, ArgError> {
    let fail = |message: String| ArgError::new(format!("standard input: {message}"));
    let doc = json::parse(text).map_err(|e| fail(e.to_string()))?;
    let Json::Object(members) = doc else {
        return Err(fail("expected an object with case and args".to_owned()));
    };
    let mut case = None;
    let mut args = None;
    // The reader of JSON has rejected a key that occurs twice.
    for (key, value) in members {
        match key.as_str() {
            "case" => case = Some(value),
            "args" => args = Some(value),
            _ => return Err(fail(format!("unknown key {key:?}"))),
        }
    }
    let case = match case {
        Some(Json::Number(text)) => text
            .parse::<usize>()
            .map_err(|_| fail(format!("the case {text} is not an integer from 0")))?,
        Some(_) => return Err(fail("the case is not a number".to_owned())),
        None => return Err(fail("the key case is missing".to_owned())),
    };
    let args = match args {
        Some(Json::Object(members)) => members,
        Some(_) => return Err(fail("args is not an object".to_owned())),
        None => return Err(fail("the key args is missing".to_owned())),
    };
    Ok(Request { case, args })
}

/// Binds the arguments of a request to the parameters by their types. Gives
/// one entry for each parameter: its value, or `None` if the request does
/// not give it. Every error is collected; with an error, nothing runs.
pub fn bind_args(
    params: &[Parameter],
    args: &[(String, Json)],
) -> Result<Vec<Option<Value>>, Vec<ArgError>> {
    let mut errors = Vec::new();
    let mut values: Vec<Option<Value>> = vec![None; params.len()];
    for (name, doc) in args {
        let Some(index) = params.iter().position(|p| p.named() && &p.name == name) else {
            errors.push(ArgError::new(format!(
                "args: the scenario has no parameter {name:?}"
            )));
            continue;
        };
        if params[index].secret {
            errors.push(ArgError::new(format!(
                "args: {name} is a secret, which args never gives"
            )));
            continue;
        }
        let ty = &params[index].ty;
        match notation::from_json(doc, ty) {
            // A marker that the reader accepts for every type is not a
            // value that a caller can give.
            Ok(v) if v.kind() == Kind::Missing => errors.push(ArgError::new(format!(
                "args: {name}: {} is not a value of the type {ty}",
                notation::write(&v)
            ))),
            Ok(v) => match complete(v, ty, name) {
                Ok(v) => values[index] = Some(v),
                Err(e) => errors.push(ArgError::new(format!("args: {e}"))),
            },
            Err(e) => errors.push(ArgError::new(format!("args: {name}: {e}"))),
        }
    }
    if errors.is_empty() {
        Ok(values)
    } else {
        Err(errors)
    }
}

/// Applies the rules of a record type to every record of `value`, as an
/// argument file does: a missing field gets its default, and a missing
/// field without one is an error unless the field is optional. Rejects
/// `$unknown` and `$redacted` at any depth, which no caller can give.
/// `at` names the place in errors.
fn complete(value: Value, ty: &Type, at: &str) -> Result<Value, String> {
    if matches!(value.kind(), Kind::Unknown | Kind::NotKept) {
        return Err(format!(
            "{at}: {} is not a value of the type {ty}",
            notation::write(&value)
        ));
    }
    match ty {
        Type::Nullable(inner) if !value.is_null() => complete(value, inner, at),
        Type::List(item) => {
            let items = value.as_list().unwrap_or_default();
            let items = items
                .iter()
                .enumerate()
                .map(|(i, v)| complete(v.clone(), item, &format!("{at}[{i}]")))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Value::list(items))
        }
        Type::Map(item) => {
            let Some(map) = value.as_map() else {
                return Ok(value);
            };
            let entries = map
                .iter()
                .map(|(k, v)| {
                    Ok((
                        Value::str(k),
                        complete(v.clone(), item, &format!("{at}.{k}"))?,
                    ))
                })
                .collect::<Result<Vec<_>, String>>()?;
            Value::map(entries)
                .map_err(|k| format!("{at}: the key {} is repeated", notation::write(&k)))
        }
        Type::Record(rt, fields) => {
            let Some(record) = value.as_record() else {
                return Ok(value);
            };
            let mut values = Vec::with_capacity(fields.len());
            for (i, field) in fields.iter().enumerate() {
                let key = rt.fields()[i].as_str();
                let v = record.get(i).cloned().unwrap_or(Value::MISSING);
                let v = match (&field.default, v.is_missing()) {
                    (_, false) => complete(v, &field.ty, &format!("{at}.{key}"))?,
                    (Some(default), true) => default.clone(),
                    (None, true) if field.optional => v,
                    (None, true) => return Err(format!("{at}: the field {key} is missing")),
                };
                values.push(v);
            }
            Ok(Value::record(rt, values))
        }
        _ => Ok(value),
    }
}

/// Loads the program of a case, the files that it was built from and the
/// parameters of its command line. `rcl_run_case` loads only the case that a
/// run asks for.
pub type Load<'a> = dyn Fn(usize) -> (Sources, Program, Vec<Parameter>) + 'a;

/// Runs the case that standard input names, of the `count` cases that
/// `load` gives. Gives the exit status.
///
/// A signal cancels the run, and no process inherits a variable of a
/// secret, as in [`super::main`].
pub fn main(program_name: &str, count: usize, load: &Load<'_>, argv: &[OsString]) -> i32 {
    run(program_name, count, &|i| load_with_hosts(load, i), argv)
}

/// A Rust caller can supply any case. A compiled module knows whether it
/// needs this reader and completes the parameters in its own loader.
fn load_with_hosts(load: &Load<'_>, index: usize) -> (Sources, Program, Vec<Parameter>) {
    let (sources, program, params) = load(index);
    (sources, program, with_inventory(params))
}

/// Runs a case whose loader supplies the complete command line parameters.
pub(crate) fn run(program_name: &str, count: usize, load: &Load<'_>, argv: &[OsString]) -> i32 {
    let closed = descriptors::fill();
    // A program of the test variant of a pack that the conformance harness
    // starts for a run case works on no real machine (conformance/README.md,
    // "Built programs").
    #[cfg(feature = "world")]
    if let Some(value) = std::env::var_os(crate::world::ENV) {
        return crate::world::with(program_name, &value, |world| {
            run_on(
                world.clock(),
                &|_| {},
                program_name,
                count,
                load,
                argv,
                &mut std::io::stdin().lock(),
                &world.secrets(),
                Output {
                    program_name,
                    target: &world.machine("local"),
                    provider: world,
                    terminal: &world.terminal(),
                    stdout: &mut std::io::stdout(),
                    stderr: &mut std::io::stderr(),
                    style: Style::for_stderr(),
                    written: Written::Notation,
                    entry: String::new(),
                    otlp: None,
                },
            )
        });
    }
    let clock = SystemClock::new();
    let status = run_on(
        &clock,
        &|options| {
            scrub_environment(options);
            signals::watch(clock.canceler());
        },
        program_name,
        count,
        load,
        argv,
        &mut std::io::stdin().lock(),
        &secrets::System::new(closed),
        Output {
            program_name,
            target: &Local,
            provider: &Direct::default(),
            terminal: &Tty::controlling(),
            stdout: &mut std::io::stdout(),
            stderr: &mut std::io::stderr(),
            style: Style::for_stderr(),
            written: Written::Notation,
            entry: String::new(),
            otlp: None,
        },
    );
    clock.finish();
    status
}

/// [`main`] with standard input, the machine, the sources of secrets, the
/// outputs and the style of the progress given, for tests.
#[allow(clippy::too_many_arguments)] // One parameter for each thing a test replaces.
pub fn run_with(
    program_name: &str,
    count: usize,
    load: &Load<'_>,
    argv: &[OsString],
    stdin: &mut dyn Read,
    target: &dyn Machine,
    outside: &dyn secrets::Outside,
    stdout: &mut dyn Write,
    stderr: &mut (dyn Write + Send),
    style: Style,
) -> i32 {
    let clock = SystemClock::new();
    let status = run_on(
        &clock,
        &|_| {},
        program_name,
        count,
        &|i| load_with_hosts(load, i),
        argv,
        stdin,
        outside,
        Output {
            program_name,
            target,
            provider: &Direct::default(),
            terminal: &Tty::controlling(),
            stdout,
            stderr,
            style,
            written: Written::Notation,
            entry: String::new(),
            otlp: None,
        },
    );
    clock.finish();
    status
}

/// Reads the request and the options, binds the arguments, obtains the
/// secrets, calls `bound`, and runs. `--version` and `--help` need no
/// input.
#[allow(clippy::too_many_arguments)] // The parameters of run_with, the clock and `bound`.
fn run_on(
    clock: &dyn Clock,
    bound: &dyn Fn(&Options),
    program_name: &str,
    count: usize,
    load: &Load<'_>,
    argv: &[OsString],
    stdin: &mut dyn Read,
    outside: &dyn secrets::Outside,
    out: Output<'_>,
) -> i32 {
    // A secret comes from its variable or the terminal.
    if let Some(option) = argv.iter().find_map(|a| {
        let a = a.to_str()?;
        ["--secret-env", "--secret-file", "--secret-fd"]
            .into_iter()
            .find(|o| a == *o || a.starts_with(&format!("{o}=")))
    }) {
        let _ = writeln!(
            out.stderr,
            "{program_name}: {option} is not an option of a program of cases: \
             give a secret as the variable RUNCIL_SECRET_name"
        );
        return exit::USAGE;
    }
    let read = |input: Input<'_>| match input {
        Input::Stdin => Err(std::io::Error::other("standard input holds the case")),
        file => read_input(file),
    };
    if let Ok(bound @ (Bound::Help | Bound::Version)) = bind(&[], argv, &read) {
        let about = About {
            program: program_name,
            params: &[],
            tags: &[],
            sources: &Sources::default(),
        };
        let printed = settle(&about, Ok(bound), out.stdout, out.stderr);
        return printed.err().unwrap_or(exit::SUCCESS);
    }
    let usage = |stderr: &mut (dyn Write + Send), errors: &[ArgError]| {
        for e in errors {
            let _ = writeln!(stderr, "{program_name}: {e}");
        }
        exit::USAGE
    };
    let mut text = String::new();
    let request = match stdin
        .read_to_string(&mut text)
        .map_err(|e| ArgError::new(format!("standard input cannot be read: {e}")))
        .and_then(|_| read_request(&text))
    {
        Ok(request) => request,
        Err(e) => return usage(out.stderr, &[e]),
    };
    if request.case >= count {
        let e = ArgError::new(format!(
            "the case {} is not in the program, which has {count} cases",
            request.case
        ));
        return usage(out.stderr, &[e]);
    }
    let (sources, program, params) = load(request.case);
    let shown = over_hosts(&params).and_then(|over| over.shown(&params));
    let shown = shown.as_deref().unwrap_or(&params);
    let given = match bind_args(shown, &request.args) {
        Ok(given) => given,
        Err(errors) => return usage(out.stderr, &errors),
    };
    let run = bind_over(shown, given, None, argv, &read);
    let about = About {
        program: program_name,
        params: shown,
        tags: tag_names(&program),
        sources: &sources,
    };
    let run = settle(&about, run, out.stdout, out.stderr);
    let (args, options) = match run {
        Ok(bound) => bound,
        Err(status) => return status,
    };
    let notified = notified::find(&program, &options.run_handlers);
    let selected = notified.and_then(|notified| {
        let selected = tags::select(&program, &options.tags, &notified)?;
        Ok((selected, notified))
    });
    let (selected, notified) = match selected {
        Ok(selected) => selected,
        Err(e) => return usage(out.stderr, &[ArgError::new(e)]),
    };
    let otlp = match export(&options) {
        Ok(otlp) => otlp,
        Err(errors) => return usage(out.stderr, &errors),
    };
    if options.check {
        return exit::SUCCESS;
    }
    let args = match with_secrets(&params, shown, args, &options, outside) {
        Ok(args) => args,
        Err(errors) => return usage(out.stderr, &errors),
    };
    bound(&options);
    let surroundings = matches!(options.history, Choice::Directory(_)).then(Surroundings::system);
    let history = surroundings.as_ref().map(|surroundings| History {
        surroundings,
        sources: &sources,
    });
    let programs = (&program, selected.as_ref(), notified);
    // A program of cases can come without its sources. The entry file of a
    // case is main.rcl.
    let entry = match sources.entry.as_str() {
        "" => "main.rcl",
        entry => entry,
    };
    let out = Output {
        entry: entry.to_owned(),
        otlp,
        ..out
    };
    run_bound(clock, programs, &params, args, options, history, out)
}

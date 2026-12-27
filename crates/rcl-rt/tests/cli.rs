//! The command line of a scenario: the rows of the tables "Options" and
//! "Values" of tool.md that slice 1 has, the argument file, help, and the
//! exit statuses.

use std::collections::HashMap;
use std::ffi::OsString;
use std::sync::LazyLock;

use rcl_rt::cli::{
    self, About, ArgError, Bound, Events, Input, Parameter, bind, exit, option_name,
};
use rcl_rt::engine::notified::Wanted;
use rcl_rt::engine::{Expr, Invocation, Program, Scenario, Sequence, Step};
use rcl_rt::event::Position;
use rcl_rt::event::record::Sources;
use rcl_rt::event::text::Style;
use rcl_rt::host::scripted::{ExecEntry, Scripted};
use rcl_rt::op::EXEC;
use rcl_rt::value::{Type, Value, notation};
use rcl_rt::{Code, EvalError, Pos};

fn ty(text: &str) -> Type {
    Type::parse(text).unwrap()
}

fn param(name: &str, t: &str, default: Option<&str>) -> Parameter {
    Parameter {
        default: default.map(str::to_owned),
        ..Parameter::new(name, ty(t))
    }
}

/// The parameters of the tests:
///
/// ```text
/// primary param release: string
/// param keep: int = 5
/// param force: bool = false
/// param servers: list[string] = []
/// param timeout: duration = 30s
/// param proxy: string? = null
/// param configDir: string = "/etc/app"
/// param ports: list[list[int]] = []
/// ```
fn params() -> Vec<Parameter> {
    vec![
        Parameter {
            primary: true,
            doc: Some("The release to deploy.\nA tag of the repository.".into()),
            ..param("release", "string", None)
        },
        Parameter {
            doc: Some("How many releases to keep.".into()),
            ..param("keep", "int", Some("5"))
        },
        param("force", "bool", Some("false")),
        param("servers", "list[string]", Some("[]")),
        param("timeout", "duration", Some("30s")),
        param("proxy", "string?", Some("null")),
        param("configDir", "string", Some("\"/etc/app\"")),
        param("ports", "list[list[int]]", Some("[]")),
    ]
}

/// What a program with these parameters and tags knows about itself.
fn about<'a>(params: &'a [Parameter], tags: &'a [String]) -> About<'a> {
    static SOURCES: LazyLock<Sources> = LazyLock::new(|| Sources {
        entry: "a/deploy.rcl".to_owned(),
        tool: "runcil 0.3.1".to_owned(),
        files: vec![("a/deploy.rcl".to_owned(), [0xab; 32])],
    });
    About {
        program: "deploy",
        params,
        tags,
        sources: &SOURCES,
    }
}

fn files() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        (
            "args.yaml",
            "release: v1.20\nkeep: 0x10\nforce: true\nservers: [web1, web2]\n",
        ),
        (
            "args.json",
            r#"{"release": "v2", "keep": 3, "ports": [[80, 443]]}"#,
        ),
        ("version.yaml", "release: 1.20\n"),
        ("empty.yaml", ""),
        ("comments.yaml", "# nothing here\n"),
        ("null.yaml", "proxy: ~\nrelease: r\n"),
        ("null-release.yaml", "release:\n"),
        ("unknown.yaml", "release: r\nbogus: 1\n"),
        ("bad.yaml", "release: [r\n"),
        ("twice.yaml", "release: a\nrelease: b\n"),
        ("wrong.yaml", "release: r\nkeep: lots\nservers: [a, [b]]\n"),
        ("bad.json", "{\"release\": \"r\",}"),
        ("list.yaml", "- a\n"),
    ])
}

fn run(argv: &[&str]) -> Result<Bound, Vec<ArgError>> {
    let files = files();
    let read = move |input: Input<'_>| {
        let Input::File(path) = input else {
            panic!("no option reads standard input");
        };
        files
            .get(path)
            .map(|s| (*s).to_owned())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"))
    };
    let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
    bind(&params(), &argv, &read)
}

/// The values that a run gets, in typed notation, for the parameters that
/// the command line gives. `-` stands for "the default".
fn bound(argv: &[&str]) -> String {
    match run(argv) {
        Ok(Bound::Run(values, _)) => params()
            .iter()
            .zip(values)
            .filter_map(|(p, v)| v.map(|v| format!("{}={}", p.name, notation::write(&v))))
            .collect::<Vec<_>>()
            .join(" "),
        Ok(Bound::Help) => "help".into(),
        Ok(Bound::Version) => "version".into(),
        Ok(Bound::Tags) => "tags".into(),
        Ok(Bound::Description) => "description".into(),
        Err(errors) => errors
            .iter()
            .map(|e| format!("error: {e}"))
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

#[test]
fn the_forms_of_an_option() {
    let rows: &[(&str, &[&str], &str)] = &[
        ("--name=value", &["--release=v1"], r#"release="v1""#),
        ("--name value", &["--release", "v1"], r#"release="v1""#),
        (
            "--name for a bool",
            &["r", "--force"],
            r#"release="r" force=true"#,
        ),
        (
            "--name=true",
            &["r", "--force=true"],
            r#"release="r" force=true"#,
        ),
        (
            "--name=false",
            &["r", "--force=false"],
            r#"release="r" force=false"#,
        ),
        (
            "--name value is not for a bool",
            &["--force", "r"],
            r#"release="r" force=true"#,
        ),
        (
            "-- ends the options",
            &["--", "--force"],
            r#"release="--force""#,
        ),
        (
            "the value of an option can look like one",
            &["r", "--keep", "-3"],
            r#"release="r" keep=-3"#,
        ),
        (
            "a value after = can hold =",
            &["--release=a=b"],
            r#"release="a=b""#,
        ),
        ("an empty value", &["--release="], r#"release="""#),
        ("a single - is a value", &["-"], r#"release="-""#),
        (
            "the primary parameter as an option",
            &["--keep=1", "--release", "r"],
            r#"release="r" keep=1"#,
        ),
        (
            "an option after the positional argument",
            &["r", "--keep=2"],
            r#"release="r" keep=2"#,
        ),
        (
            "the option of a camel-case name",
            &["r", "--config-dir", "/srv"],
            r#"release="r" configDir="/srv""#,
        ),
        ("--help", &["--keep=x", "--help"], "help"),
        (
            "--version as a parameter value",
            &["--release", "--version"],
            r#"release="--version""#,
        ),
        (
            "--version after the end of the options",
            &["--", "--version"],
            r#"release="--version""#,
        ),
        ("-h", &["-h"], "help"),
        (
            "--help as the value of an option",
            &["--release", "--help"],
            r#"release="--help""#,
        ),
    ];
    for (name, argv, want) in rows {
        assert_eq!(bound(argv), *want, "{name}: {argv:?}");
    }
}

#[test]
fn errors_of_options() {
    let rows: &[(&str, &[&str], &str)] = &[
        (
            "an unknown option",
            &["r", "--nope"],
            "error: unknown option --nope",
        ),
        (
            "the name as declared",
            &["r", "--configDir=/x"],
            "error: unknown option --configDir",
        ),
        (
            "no short options",
            &["r", "-k", "3"],
            "error: unknown option -k",
        ),
        (
            "a positional argument that starts with a hyphen",
            &["-r"],
            "error: unknown option -r\nerror: the parameter release is required: give it with --release or the positional argument",
        ),
        // An argument after an unknown option can be a secret, so no message
        // shows it. It can be positional too, so nothing is missing.
        (
            "an unknown option with an argument after it",
            &["--tokn", "hunter2", "hunter3"],
            "error: unknown option --tokn",
        ),
        (
            "an argument before an unknown option",
            &["r", "s", "--tokn", "hunter2"],
            r#"error: unknown option --tokn
error: unexpected argument "s": release takes one value"#,
        ),
        (
            "an argument with a hyphen after an unknown option",
            &["r", "--tokn", "-hunter2", "--nope=1", "--wrong"],
            "error: unknown option --tokn\nerror: the argument 3 is an unknown option\nerror: the argument 4 is an unknown option\nerror: unknown option --wrong",
        ),
        (
            "a known option after an unknown one",
            &["r", "--tokn", "--keep=x"],
            "error: unknown option --tokn\nerror: --keep: \"x\" is not a value of the type int",
        ),
        (
            "a value after one hyphen",
            &["r", "-token=hunter2"],
            "error: unknown option -token",
        ),
        (
            "an option without its value",
            &["r", "--keep"],
            "error: the option --keep needs a value",
        ),
        (
            "an option twice",
            &["r", "--keep=1", "--keep=2"],
            "error: the option --keep is given twice",
        ),
        (
            "the primary parameter both ways",
            &["r", "--release=s"],
            "error: release is given both as --release and as a positional argument",
        ),
        (
            "two positional arguments",
            &["r", "s"],
            r#"error: unexpected argument "s": release takes one value"#,
        ),
        (
            "the hosts of a scenario without an inventory",
            &["r", "--inventory=hosts.yaml", "--limit=web", "--forks=2"],
            "error: unknown option --inventory\nerror: unknown option --limit\nerror: unknown option --forks",
        ),
        (
            "--history without a value",
            &["r", "--history"],
            "error: the option --history needs a path",
        ),
        (
            "--history with an empty value",
            &["r", "--history="],
            "error: the option --history needs a path",
        ),
        (
            "--history twice",
            &["r", "--history=a", "--history=b"],
            "error: the option --history is given twice",
        ),
        (
            "--run-label without an equals sign",
            &["r", "--run-label=revision"],
            "error: the option --run-label needs key=value: a key of at most 63 lower-case letters, digits, ., _, - and / that starts with a letter, and a value of 1 to 256 characters without a control character",
        ),
        (
            "--run-label with a line feed",
            &["r", "--run-label", "note=a\nb"],
            "error: the option --run-label needs key=value: a key of at most 63 lower-case letters, digits, ., _, - and / that starts with a letter, and a value of 1 to 256 characters without a control character",
        ),
        (
            "--run-label with a key twice",
            &["r", "--run-label=a=1", "--run-label=a=2"],
            "error: the option --run-label gives the key a twice",
        ),
        (
            "--no-history with a value",
            &["r", "--no-history=true"],
            "error: the option --no-history takes no value",
        ),
        (
            "--no-history twice",
            &["r", "--no-history", "--no-history"],
            "error: the option --no-history is given twice",
        ),
        (
            "--history and --no-history",
            &["r", "--history=a", "--no-history"],
            "error: the options --history and --no-history exclude each other",
        ),
        (
            "--progress with another word",
            &["r", "--progress=color"],
            "error: the option --progress takes auto, terminal or lines",
        ),
        (
            "--progress twice",
            &["r", "--progress", "lines", "--progress=lines"],
            "error: the option --progress is given twice",
        ),
        (
            "--secrets-fd with a word",
            &["r", "--secrets-fd=keys"],
            "error: the option --secrets-fd needs the number of a file descriptor",
        ),
        (
            "--secrets-fd twice",
            &["r", "--secrets-fd=0", "--secrets-fd=0"],
            "error: the option --secrets-fd is given twice",
        ),
        (
            "the id of a run that is no UUID",
            &["r", "--runcil:run=../x"],
            "error: the option --runcil:run needs a UUID in lower case",
        ),
        (
            "--reconnect-timeout with a number",
            &["r", "--reconnect-timeout=15"],
            "error: the option --reconnect-timeout needs a duration such as 15m",
        ),
        (
            "--reconnect-timeout with a time before zero",
            &["r", "--reconnect-timeout=-15m"],
            "error: the option --reconnect-timeout needs a duration such as 15m",
        ),
        (
            "--reconnect-timeout twice",
            &["r", "--reconnect-timeout", "15m", "--reconnect-timeout=1h"],
            "error: the option --reconnect-timeout is given twice",
        ),
        (
            "--exit-code without --dry-run",
            &["r", "--exit-code"],
            "error: the option --exit-code needs --dry-run",
        ),
        (
            "--exit-code with a value",
            &["r", "--dry-run", "--exit-code=yes"],
            "error: the option --exit-code takes no value",
        ),
        (
            "--help with a value",
            &["r", "--help=yes"],
            "error: the option --help takes no value",
        ),
        (
            "--version with a value",
            &["r", "--version=yes"],
            "error: the option --version takes no value",
        ),
        (
            "--verbose with a value",
            &["r", "--verbose=yes"],
            "error: the option --verbose takes no value",
        ),
        (
            "--events with another format",
            &["r", "--events=yaml"],
            r#"error: the option --events takes text or json, not "yaml""#,
        ),
        (
            "--events without its value",
            &["r", "--events"],
            "error: the option --events needs a value",
        ),
        (
            "--events twice",
            &["r", "--events=json", "--events", "text"],
            "error: the option --events is given twice",
        ),
        (
            "a missing required parameter",
            &["--keep=1"],
            "error: the parameter release is required: give it with --release or the positional argument",
        ),
        (
            "all errors together",
            &["--keep=x", "--force=yes", "--nope"],
            "error: unknown option --nope\nerror: --keep: \"x\" is not a value of the type int\nerror: --force: \"yes\" is not a value of the type bool\nerror: the parameter release is required: give it with --release or the positional argument",
        ),
    ];
    for (name, argv, want) in rows {
        assert_eq!(bound(argv), *want, "{name}: {argv:?}");
    }
}

#[test]
fn values_by_type() {
    let rows: &[(&str, &[&str], &str)] = &[
        (
            "string: the text as it is",
            &[" a b "],
            r#"release=" a b ""#,
        ),
        ("int", &["r", "--keep=007"], r#"release="r" keep=7"#),
        (
            "int, negative",
            &["r", "--keep=-12"],
            r#"release="r" keep=-12"#,
        ),
        ("bool", &["r", "--force=true"], r#"release="r" force=true"#),
        (
            "duration",
            &["r", "--timeout=1m30s"],
            r#"release="r" timeout={"$duration":"1m30s"}"#,
        ),
        (
            "T? as T",
            &["r", "--proxy=null"],
            r#"release="r" proxy="null""#,
        ),
        (
            "list: the option once for every element",
            &["r", "--servers=a", "--servers", "b"],
            r#"release="r" servers=["a","b"]"#,
        ),
    ];
    for (name, argv, want) in rows {
        assert_eq!(bound(argv), *want, "{name}: {argv:?}");
    }
    let errors: &[(&str, &[&str], &str)] = &[
        (
            "int with +",
            &["r", "--keep=+1"],
            "error: --keep: \"+1\" is not a value of the type int",
        ),
        (
            "int in hex",
            &["r", "--keep=0x10"],
            "error: --keep: \"0x10\" is not a value of the type int",
        ),
        (
            "int out of range",
            &["r", "--keep=9223372036854775808"],
            "error: --keep: \"9223372036854775808\" is not a value of the type int",
        ),
        (
            "int with spaces",
            &["r", "--keep= 1"],
            "error: --keep: \" 1\" is not a value of the type int",
        ),
        (
            "bool in capitals",
            &["r", "--force=True"],
            "error: --force: \"True\" is not a value of the type bool",
        ),
        (
            "duration",
            &["r", "--timeout=30"],
            "error: --timeout: \"30\" is not a value of the type duration",
        ),
        (
            "a nested list goes through the file",
            &["r", "--ports=1"],
            "error: --ports: a value of the type list[list[int]] is given through the argument file",
        ),
    ];
    for (name, argv, want) in errors {
        assert_eq!(bound(argv), *want, "{name}: {argv:?}");
    }
}

#[test]
fn a_list_as_the_primary_parameter() {
    let params = vec![Parameter {
        primary: true,
        ..param("hosts", "list[string]", None)
    }];
    let argv: Vec<OsString> = ["a", "--", "-b", "c"].iter().map(OsString::from).collect();
    let read = |_: Input<'_>| -> std::io::Result<String> { unreachable!() };
    let Ok(Bound::Run(values, _)) = bind(&params, &argv, &read) else {
        panic!("not bound");
    };
    assert_eq!(
        notation::write(values[0].as_ref().unwrap()),
        r#"["a","-b","c"]"#
    );
}

#[test]
fn a_scenario_without_a_primary_parameter() {
    let params = vec![param("keep", "int", Some("5"))];
    let argv = vec![OsString::from("x")];
    let read = |_: Input<'_>| -> std::io::Result<String> { unreachable!() };
    let errors = bind(&params, &argv, &read).unwrap_err();
    assert_eq!(
        errors[0].message,
        r#"unexpected argument "x": the scenario has no primary parameter"#
    );
}

#[test]
fn the_argument_file() {
    let rows: &[(&str, &[&str], &str)] = &[
        (
            "YAML",
            &["--args-file", "args.yaml"],
            r#"release="v1.20" keep=16 force=true servers=["web1","web2"]"#,
        ),
        (
            "JSON",
            &["--args-file=args.json"],
            r#"release="v2" keep=3 ports=[[80,443]]"#,
        ),
        (
            "a plain scalar as a string",
            &["--args-file=version.yaml"],
            r#"release="1.20""#,
        ),
        (
            "an option wins",
            &["--args-file=args.json", "--keep=9"],
            r#"release="v2" keep=9 ports=[[80,443]]"#,
        ),
        (
            "a list from the command line replaces the list of the file",
            &["--args-file=args.yaml", "--servers=db"],
            r#"release="v1.20" keep=16 force=true servers=["db"]"#,
        ),
        (
            "the positional argument wins",
            &["s", "--args-file=args.json"],
            r#"release="s" keep=3 ports=[[80,443]]"#,
        ),
        (
            "an empty file",
            &["r", "--args-file=empty.yaml"],
            r#"release="r""#,
        ),
        (
            "a file of comments",
            &["r", "--args-file=comments.yaml"],
            r#"release="r""#,
        ),
        (
            "null blocks the default",
            &["--args-file=null.yaml"],
            r#"release="r" proxy=null"#,
        ),
    ];
    for (name, argv, want) in rows {
        assert_eq!(bound(argv), *want, "{name}: {argv:?}");
    }
    let errors: &[(&str, &[&str], &str)] = &[
        (
            "null for a type that is not nullable",
            &["--args-file=null-release.yaml"],
            "error: the argument file null-release.yaml: RCL6103 /release: expected string, found null",
        ),
        (
            "a key that is not a parameter",
            &["--args-file=unknown.yaml"],
            r#"error: the argument file unknown.yaml: /bogus: the scenario has no parameter "bogus""#,
        ),
        (
            "YAML that is not valid",
            &["r", "--args-file=bad.yaml"],
            "error: the argument file bad.yaml: RCL6101",
        ),
        (
            "JSON that is not valid",
            &["r", "--args-file=bad.json"],
            "error: the argument file bad.json: RCL6101",
        ),
        (
            "a key twice",
            &["--args-file=twice.yaml"],
            "error: the argument file twice.yaml: RCL6102",
        ),
        (
            "every value that does not fit",
            &["--args-file=wrong.yaml"],
            "error: the argument file wrong.yaml: RCL6103 /keep: expected int, found a string\nerror: the argument file wrong.yaml: RCL6103 /servers/1: expected string, found an array",
        ),
        (
            "a document that is not an object",
            &["r", "--args-file=list.yaml"],
            "error: the argument file list.yaml: the document is not an object of arguments",
        ),
        (
            "a file that cannot be read",
            &["r", "--args-file=none.yaml"],
            "error: the argument file none.yaml cannot be read: no such file",
        ),
        (
            "the option twice",
            &["r", "--args-file=args.yaml", "--args-file=args.json"],
            "error: the option --args-file is given twice",
        ),
    ];
    for (name, argv, want) in errors {
        let got = bound(argv);
        assert!(
            got.starts_with(want),
            "{name}: {argv:?}\n got: {got}\nwant: {want}"
        );
    }
}

/// An error in the argument file is one error: the parameters that the file
/// gives are not missing. If the file cannot be read, nobody knows which
/// ones it gives.
#[test]
fn an_error_in_the_argument_file_makes_no_parameter_missing() {
    let params = vec![
        Parameter {
            primary: true,
            ..param("n", "int", None)
        },
        param("name", "string", None),
        param("other", "string", None),
    ];
    let missing = |name: &str| format!("the parameter {name} is required: give it with --{name}");
    let rows: [(&str, &str, &[&str], Vec<String>); 5] = [
        (
            "a key that is no parameter",
            "{n: 3, name: a, other: b, zzz: 1}",
            &[],
            vec![r#"the argument file f.yaml: /zzz: the scenario has no parameter "zzz""#.into()],
        ),
        (
            "a value of another type",
            "{n: x, name: a, other: b}",
            &[],
            vec!["the argument file f.yaml: RCL6103 /n: expected int, found a string".into()],
        ),
        (
            "a parameter that the file does not give",
            "{n: x, name: a}",
            &[],
            vec![
                "the argument file f.yaml: RCL6103 /n: expected int, found a string".into(),
                missing("other"),
            ],
        ),
        (
            "an error of the command line next to it",
            "{n: x, name: a, other: b}",
            &["--nope"],
            vec![
                "unknown option --nope".into(),
                "the argument file f.yaml: RCL6103 /n: expected int, found a string".into(),
            ],
        ),
        (
            "a file that is no object",
            "[1, 2]",
            &[],
            vec!["the argument file f.yaml: the document is not an object of arguments".into()],
        ),
    ];
    for (name, file, argv, want) in rows {
        let mut argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        argv.push("--args-file=f.yaml".into());
        let read = |_: Input<'_>| Ok(file.to_owned());
        let errors = bind(&params, &argv, &read).unwrap_err();
        let errors: Vec<String> = errors.into_iter().map(|e| e.message).collect();
        assert_eq!(errors, want, "{name}");
    }
}

/// A standard output that fails with one kind of error.
struct Failing(std::io::ErrorKind);

impl std::io::Write for Failing {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(self.0.into())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A program whose output is lost, as on a full disk, says so and ends with
/// 1, although its run succeeded. A pipe whose reader has ended is no error
/// (tool.md, section "Cancellation").
#[test]
fn an_output_that_cannot_be_written_is_a_failure_of_the_program() {
    use std::io::ErrorKind::{BrokenPipe, StorageFull};
    let params = vec![Parameter {
        primary: true,
        ..param("cmd", "list[string]", None)
    }];
    let output = "the output cannot be written: ";
    let report = "the report of the dry run cannot be written: ";
    let rows: [(&[&str], &str, &str); 6] = [
        (&["deploy"], output, "error: "),
        (&["--events=json", "deploy"], output, r#""event":"warning""#),
        (&["--dry-run", "deploy"], report, "error: "),
        (&["--dry-run", "--exit-code", "deploy"], report, "error: "),
        (&["--help"], "standard output cannot be written: ", "app: "),
        (
            &["--version"],
            "standard output cannot be written: ",
            "app: ",
        ),
    ];
    for (argv, message, start) in rows {
        for kind in [StorageFull, BrokenPipe] {
            let machine = Scripted::new("local", vec![ExecEntry::exit(&["deploy"], 0, "ok\n", "")]);
            let args: Vec<OsString> = argv.iter().map(OsString::from).collect();
            let mut err = Vec::new();
            let status = cli::run_with(
                "app",
                &program(),
                &params,
                &args,
                &machine,
                &rcl_rt::cli::secrets::System::default(),
                &mut Failing(kind),
                &mut err,
                Style::default(),
            );
            let err = String::from_utf8(err).unwrap();
            let lines: Vec<&str> = err.lines().filter(|l| l.contains(message)).collect();
            if kind == BrokenPipe {
                let left = argv.contains(&"--exit-code");
                let want = if left {
                    exit::CANNOT_SAY
                } else {
                    exit::SUCCESS
                };
                assert_eq!(status, want, "{argv:?}: {err}");
                assert!(lines.is_empty(), "{argv:?}: {err}");
                continue;
            }
            assert_eq!(status, exit::FAILED, "{argv:?}: {err}");
            assert_eq!(lines.len(), 1, "{argv:?}: {err}");
            assert!(lines[0].contains(start), "{argv:?}: {err}");
            if argv.contains(&"--events=json") {
                // The end of the run stays the last event.
                let last = err.lines().last().unwrap();
                assert!(last.contains(r#""event":"end""#), "{err}");
                assert!(last.contains(r#""status":"success""#), "{err}");
            }
        }
    }
}

/// The summary counts a step as the record of the run does (tool.md, section
/// "The lines"): a process may have changed something.
#[test]
fn a_change_that_nobody_knows_counts_as_a_change() {
    let params = vec![Parameter {
        primary: true,
        ..param("cmd", "list[string]", None)
    }];
    let machine = Scripted::new("local", vec![ExecEntry::exit(&["deploy"], 0, "ok\n", "")]);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    cli::run_with(
        "app",
        &program(),
        &params,
        &["deploy".into()],
        &machine,
        &rcl_rt::cli::secrets::System::default(),
        &mut out,
        &mut err,
        Style::default(),
    );
    let err = String::from_utf8(err).unwrap();
    assert!(
        err.starts_with("Success: 0 ok, 1 changed, 0 skipped, 0 failed"),
        "{err}"
    );
}

#[test]
fn option_names() {
    let rows = [
        ("release", "release"),
        ("configDir", "config-dir"),
        ("max_retries", "max-retries"),
        ("HTTPPort", "httpport"),
        ("httpPort2", "http-port2"),
        ("v2Name", "v2-name"),
        ("a_B", "a-b"),
    ];
    for (name, want) in rows {
        assert_eq!(option_name(name), want, "{name}");
    }
    assert!(cli::TOOL_OPTIONS.contains(&"args-file"));
}

#[test]
fn help_lists_every_parameter() {
    let want = "\
Usage: deploy [options] [--] <release>

Parameters:
  --release <string>  (positional, required)
      The release to deploy.
      A tag of the repository.
  --keep <int>  (default: 5)
      How many releases to keep.
  --force  (default: false)
  --servers <list[string]>  (default: [], repeat for each element)
  --timeout <duration>  (default: 30s)
  --proxy <string?>  (default: null)
  --config-dir <string>  (default: \"/etc/app\")
  --ports <list[list[int]]>  (default: [], argument file only)

Options:
  --args-file <path>  Read arguments from a YAML file, or JSON if the name ends in .json
  --describe          Print the parameters, the secrets, the tags and the options
                      as JSON and run nothing
  --dry-run           Go through the scenario and change nothing
  --events <format>   Report the run as text, or as JSON lines with json
  --exit-code         With --dry-run: end with 4 for a difference, 5 for other work left
  -h, --help          Print this help
  --history <path>    Write the record of the run into this directory
  --list-tags         Print the tags of the scenario and run nothing
  --no-history        Write no record of the run
  --otlp              Send the run to the collector of OpenTelemetry that the
                      variables OTEL_EXPORTER_OTLP_... name
  --progress <form>   Report the run as for a terminal, or as lines; auto looks at
                      standard error
  --reconnect-timeout <time>
                      How long to wait for a machine whose connection was lost,
                      such as 15m
  --run-handlers <list>
                      Run these handlers although nothing notified them: names
                      and positions with commas between them, or all
  --run-label <key>=<value>
                      Put a value of the caller into the record of the run
  --skip-tags <list>  Leave out the steps with one of these tags
  --tags <list>       Perform only the steps with one of these tags, separated by
                      commas, and the steps with the tag always
  --verbose           Show the output of processes, and in the report of a dry
                      run every element of a long list
  --version           Print the program name and runtime version
";
    assert_eq!(cli::help("deploy", &params()), want);
}

/// `exec [cmd...]` whose output is the text of its result.
fn program() -> Program {
    let inv = Invocation::new(&EXEC, Pos(0))
        .arg("cmd", Expr::new(Pos(1), |_, f| Ok(f.get(1, 0).clone())))
        .unwrap()
        .slot(1);
    Program {
        positions: vec![
            Position::new("main.rcl", 3, 1),
            Position::new("main.rcl", 3, 6),
        ],
        scenario: Scenario {
            params: vec![rcl_rt::engine::Param::new("cmd", 0)],
            seq: Sequence {
                slots: 2,
                steps: vec![Step::Invoke(inv)],
                handlers: Vec::new(),
                output: Some(Expr::new(Pos(0), |_, f| {
                    let r = f.get(0, 1).as_record().unwrap();
                    match r.field("text") {
                        Some(t) => Ok(t.clone()),
                        None => Err(rcl_rt::engine::Stop::Error(EvalError::new(
                            Code::OPERATION_FAILED,
                            Pos(0),
                            "no text",
                        ))),
                    }
                })),
                sessions: Vec::new(),
                sel: None,
            },
        },
    }
}

#[test]
fn version_needs_no_parameters_or_argument_file() {
    for argv in [
        vec!["--version"],
        vec!["--args-file", "missing.yaml", "--version"],
    ] {
        let argv = argv.iter().map(OsString::from).collect::<Vec<_>>();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let result = cli::arguments(&about(&params(), &[]), &argv, &mut stdout, &mut stderr);
        assert_eq!(result, Err(exit::SUCCESS));
        assert_eq!(
            String::from_utf8(stdout).unwrap(),
            concat!("deploy (Runcil runtime ", env!("CARGO_PKG_VERSION"), ")\n")
        );
        assert!(stderr.is_empty());
    }
}

#[test]
fn exit_statuses() {
    let params = vec![Parameter {
        primary: true,
        ..param("cmd", "list[string]", None)
    }];
    let rows: &[(&[&str], i32, &str, &str)] = &[
        (
            &["--", "deploy", "--now"],
            exit::SUCCESS,
            "\"done\"\n",
            "Success:",
        ),
        (&["broken"], exit::FAILED, "", "RCL5101"),
        (&[], exit::USAGE, "", "app: the parameter cmd is required"),
        (
            &["--version"],
            exit::SUCCESS,
            concat!("app (Runcil runtime ", env!("CARGO_PKG_VERSION"), ")\n"),
            "",
        ),
        (
            &["--help"],
            exit::SUCCESS,
            "Usage: app [options] [--] <cmd>...\n",
            "",
        ),
    ];
    for (argv, status, stdout, stderr) in rows {
        let machine = Scripted::new(
            "local",
            vec![
                ExecEntry::exit(&["deploy", "--now"], 0, "done\n", ""),
                ExecEntry::exit(&["broken"], 7, "", "it broke\n"),
            ],
        );
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let got = cli::run_with(
            "app",
            &program(),
            &params,
            &argv,
            &machine,
            &rcl_rt::cli::secrets::System::default(),
            &mut out,
            &mut err,
            Style::default(),
        );
        let out = String::from_utf8(out).unwrap();
        let err = String::from_utf8(err).unwrap();
        assert_eq!(got, *status, "{argv:?}: {err}");
        assert!(out.starts_with(stdout), "{argv:?}: stdout {out:?}");
        if stderr.is_empty() {
            assert!(err.is_empty(), "{argv:?}: stderr {err:?}");
        } else {
            assert!(err.contains(stderr), "{argv:?}: stderr {err:?}");
        }
        if *status == exit::FAILED {
            assert!(err.contains("it broke"), "{err}");
        }
    }
}

/// `--progress` takes the place of what standard error is.
#[test]
fn the_progress_can_be_for_a_terminal_that_is_somewhere_else() {
    // A terminal rewrites a titled step even when NO_COLOR disables colors.
    let mut titled = program();
    let Step::Invoke(step) = &mut titled.scenario.seq.steps[0] else {
        unreachable!()
    };
    step.title = Some(Expr::new(Pos(0), |_, _| Ok(Value::str("Deploy"))));
    let terminal = Style::detect(true, None);
    let rows: [(&[&str], Style, bool); 6] = [
        (&[], Style::default(), false),
        (&[], terminal, true),
        (&["--progress=auto"], terminal, true),
        (&["--progress=terminal"], Style::default(), true),
        (&["--progress", "lines"], terminal, false),
        (&["--progress=terminal", "--events=json"], terminal, false),
    ];
    for (options, style, rewrites) in rows {
        let words = [options, &["--", "deploy"]].concat();
        let argv: Vec<OsString> = words.iter().map(OsString::from).collect();
        let params = [Parameter {
            primary: true,
            ..param("cmd", "list[string]", None)
        }];
        let machine = Scripted::new("local", vec![ExecEntry::exit(&["deploy"], 0, "", "")]);
        let mut err = Vec::new();
        let status = cli::run_with(
            "app",
            &titled,
            &params,
            &argv,
            &machine,
            &rcl_rt::cli::secrets::System::default(),
            &mut Vec::new(),
            &mut err,
            style,
        );
        assert_eq!(status, exit::SUCCESS, "{options:?}");
        let progress = String::from_utf8(err).unwrap();
        assert_eq!(
            progress.contains("\r\x1b[2K"),
            rewrites,
            "{options:?} {style:?}"
        );
        assert_eq!(
            progress.contains("running"),
            rewrites,
            "{options:?} {style:?}"
        );
    }
}

#[test]
fn verbose_is_an_option_of_the_tool() {
    let rows: [(&[&str], bool); 3] = [
        (&["r"], false),
        (&["r", "--verbose"], true),
        (&["--verbose", "r", "--keep=1"], true),
    ];
    for (argv, verbose) in rows {
        match run(argv) {
            Ok(Bound::Run(_, options)) => assert_eq!(options.verbose, verbose, "{argv:?}"),
            other => panic!("{argv:?}: {other:?}"),
        }
    }
}

#[test]
fn run_handlers_takes_all_or_a_list() {
    let listed = |words: &[&str]| Wanted::Listed(words.iter().map(ToString::to_string).collect());
    let rows: [(&[&str], Wanted); 5] = [
        (&["r"], Wanted::Nothing),
        (&["r", "--run-handlers", "all"], Wanted::All),
        (&["--run-handlers", "restart", "r"], listed(&["restart"])),
        (
            &["r", "--run-handlers=restart,a/b.rcl:3:9"],
            listed(&["restart", "a/b.rcl:3:9"]),
        ),
        (&["r", "--run-handlers=a.rcl:3:9"], listed(&["a.rcl:3:9"])),
    ];
    for (argv, wanted) in rows {
        match run(argv) {
            Ok(Bound::Run(_, options)) => assert_eq!(options.run_handlers, wanted, "{argv:?}"),
            other => panic!("{argv:?}: {other:?}"),
        }
    }
    let needs = "the option --run-handlers needs all, or names and positions of handlers with \
                 commas between them";
    let twice = "the option --run-handlers is given twice";
    let rows: [(&[&str], &str); 7] = [
        (&["r", "--run-handlers"], needs),
        (&["r", "--run-handlers="], needs),
        (&["r", "--run-handlers=restart,"], needs),
        (&["r", "--run-handlers=restart,,reload"], needs),
        (&["r", "--run-handlers=all,restart"], needs),
        (&["r", "--run-handlers=all", "--run-handlers=all"], twice),
        (
            &["r", "--run-handlers=restart", "--run-handlers=reload"],
            twice,
        ),
    ];
    for (argv, message) in rows {
        let errors = run(argv).expect_err("an error");
        let texts: Vec<_> = errors.iter().map(ToString::to_string).collect();
        assert_eq!(texts, [message], "{argv:?}");
    }
}

#[test]
fn events_selects_the_report_of_the_run() {
    let rows: [(&[&str], Events); 4] = [
        (&["r"], Events::Text),
        (&["r", "--events", "json"], Events::Json),
        (&["--events=json", "r"], Events::Json),
        (&["r", "--events=text"], Events::Text),
    ];
    for (argv, events) in rows {
        match run(argv) {
            Ok(Bound::Run(_, options)) => assert_eq!(options.events, events, "{argv:?}"),
            other => panic!("{argv:?}: {other:?}"),
        }
    }
}

/// With `--events json` standard error holds the stream and nothing else:
/// the error of a failed run is its last event, and no text follows it. An
/// error of the arguments is text as without the option.
#[test]
fn the_stream_takes_the_place_of_the_progress() {
    let params = vec![Parameter {
        primary: true,
        ..param("cmd", "list[string]", None)
    }];
    let rows: [(&[&str], i32, &str); 4] = [
        (
            &["--events", "json", "--", "deploy"],
            exit::SUCCESS,
            r#""status":"success""#,
        ),
        (
            &["--events=json", "broken"],
            exit::FAILED,
            r#""code":"RCL5101""#,
        ),
        (
            &["--events=json", "--verbose", "broken"],
            exit::FAILED,
            r#""code":"RCL5101""#,
        ),
        (&["--events=json"], exit::USAGE, ""),
    ];
    for (argv, status, last) in rows {
        let machine = Scripted::new(
            "local",
            vec![
                ExecEntry::exit(&["deploy"], 0, "done\n", ""),
                ExecEntry::exit(&["broken"], 7, "", "it broke\n"),
            ],
        );
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let got = cli::run_with(
            "app",
            &program(),
            &params,
            &argv,
            &machine,
            &rcl_rt::cli::secrets::System::default(),
            &mut out,
            &mut err,
            Style::default(),
        );
        let err = String::from_utf8(err).unwrap();
        assert_eq!(got, status, "{argv:?}: {err}");
        if status == exit::USAGE {
            assert!(err.starts_with("app: "), "{argv:?}: {err}");
            continue;
        }
        let lines: Vec<&str> = err.lines().collect();
        assert!(
            lines
                .iter()
                .all(|l| l.starts_with(r#"{"version":1,"event":""#)),
            "{argv:?}: {err}"
        );
        let end = lines.last().unwrap();
        assert!(
            end.contains(r#""event":"end""#) && end.contains(last),
            "{argv:?}: {end}"
        );
        let output = lines.iter().any(|l| l.contains(r#""event":"output""#));
        assert_eq!(output, argv.iter().any(|a| a == "--verbose"), "{argv:?}");
    }
}

/// `--tags` and `--skip-tags` take lists with commas, each tag counts once,
/// and the lists of one option are joined. Neither binds a parameter.
#[test]
fn the_options_of_tags() {
    let list = |option: &str, value: &str| {
        format!("the option --{option} takes tags with commas between them, not {value:?}")
    };
    type Want = Result<(&'static str, &'static str), String>;
    let rows: &[(&[&str], Want)] = &[
        (&["r"], Ok(("", ""))),
        (&["r", "--tags=patch"], Ok(("patch", ""))),
        (&["--tags", "patch", "r"], Ok(("patch", ""))),
        (
            &["r", "--tags=b,Z,a", "--tags=_x,a", "--skip-tags=c-d,c_2"],
            Ok(("Z _x a b", "c-d c_2")),
        ),
        (&["r", "--tags="], Err(list("tags", ""))),
        (&["r", "--tags=a,"], Err(list("tags", "a,"))),
        (&["r", "--tags=,a"], Err(list("tags", ",a"))),
        (&["r", "--skip-tags=a,,b"], Err(list("skip-tags", "a,,b"))),
        (&["r", "--tags=a, b"], Err(list("tags", "a, b"))),
        (&["r", "--tags=2fa"], Err(list("tags", "2fa"))),
        (&["r", "--tags=a-2"], Err(list("tags", "a-2"))),
        (&["r", "--tags=-a"], Err(list("tags", "-a"))),
        (&["r", "--tags=caf\u{e9}"], Err(list("tags", "caf\u{e9}"))),
        (
            &["r", "--tags"],
            Err("the option --tags needs a value".to_owned()),
        ),
    ];
    for (argv, want) in rows {
        let got = run(argv).map(|bound| match bound {
            Bound::Run(_, options) => options.tags,
            other => panic!("{argv:?}: {other:?}"),
        });
        match (got, want) {
            (Ok(got), Ok((tags, skip_tags))) => {
                assert_eq!(got.tags.join(" "), *tags, "{argv:?}");
                assert_eq!(got.skip_tags.join(" "), *skip_tags, "{argv:?}");
            }
            (Err(errors), Err(want)) => {
                let errors: Vec<_> = errors.iter().map(ToString::to_string).collect();
                assert_eq!(errors, [want.as_str()], "{argv:?}");
            }
            (got, want) => panic!("{argv:?}: {got:?}, not {want:?}"),
        }
    }
}

/// `--describe` says as JSON what `--help` says, and shows no argument.
#[test]
fn describe_prints_what_a_program_takes() {
    let mut all = params();
    all.push(Parameter {
        secret: true,
        doc: Some("The token of the \"registry\".".into()),
        ..param("token", "string", None)
    });
    let tags = ["config".to_owned(), "patch".to_owned()];
    let print = |params: &[Parameter], argv: &[&str]| {
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let result = cli::arguments(&about(params, &tags), &argv, &mut stdout, &mut stderr);
        assert_eq!(result, Err(exit::SUCCESS), "{argv:?}");
        assert!(stderr.is_empty(), "{argv:?}");
        String::from_utf8(stdout).unwrap()
    };
    let text = print(&all, &["--describe", "--keep=7", "--list-tags"]);
    let (facts, options) = text.split_once(r#","options":["#).expect("the options");
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        std::env::consts::OS
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    let files = format!(r#"{{"a/deploy.rcl":"{}"}}"#, "ab".repeat(32));
    let want = [
        format!(
            r#"{{"version":1,"program":{{"entry":"a/deploy.rcl","tool":"runcil 0.3.1","files":{files}}},"#
        ),
        format!(r#""language":1,"target":"{os}/{arch}","params":["#),
        r#"{"name":"release","option":"--release","positional":true,"type":"string","#.into(),
        r#""required":true,"doc":"The release to deploy.\nA tag of the repository."},"#.into(),
        r#"{"name":"keep","option":"--keep","positional":false,"type":"int","#.into(),
        r#""required":false,"defaultSource":"5","doc":"How many releases to keep."},"#.into(),
        r#"{"name":"force","option":"--force","positional":false,"type":"bool","#.into(),
        r#""required":false,"defaultSource":"false"},"#.into(),
        r#"{"name":"servers","option":"--servers","positional":false,"type":"list[string]","#
            .into(),
        r#""required":false,"defaultSource":"[]"},"#.into(),
        r#"{"name":"timeout","option":"--timeout","positional":false,"type":"duration","#.into(),
        r#""required":false,"defaultSource":"30s"},"#.into(),
        r#"{"name":"proxy","option":"--proxy","positional":false,"type":"string?","#.into(),
        r#""required":false,"defaultSource":"null"},"#.into(),
        r#"{"name":"configDir","option":"--config-dir","positional":false,"type":"string","#.into(),
        r#""required":false,"defaultSource":"\"/etc/app\""},"#.into(),
        r#"{"name":"ports","positional":false,"type":"list[list[int]]","#.into(),
        r#""required":false,"defaultSource":"[]"}],"#.into(),
        r#""secrets":[{"name":"token","type":"string","doc":"The token of the \"registry\"."}],"#
            .into(),
        r#""tags":["config","patch"]"#.into(),
    ];
    assert_eq!(facts, want.concat());

    // The options are those that the help lists.
    assert!(options.ends_with("]}\n"));
    for (params, some) in [(&all[..], "--secrets-fd"), (&all[..8], "--tags")] {
        let text = print(params, &["--describe"]);
        let (_, options) = text.split_once(r#","options":["#).expect("the options");
        let options: Vec<&str> = options.split('"').filter(|o| o.starts_with("--")).collect();
        assert!(
            options.is_sorted() && options.contains(&some),
            "{options:?}"
        );
        let help = print(params, &["--help"]);
        let (_, help) = help.split_once("\nOptions:\n").expect("the options");
        let mut listed: Vec<&str> = help
            .lines()
            .filter(|line| line.starts_with("  -"))
            .filter_map(|line| line.split(' ').find(|word| word.starts_with("--")))
            .collect();
        listed.sort_unstable();
        assert_eq!(options, listed);
    }
}

/// Both options bind no argument, so they need no required parameter and read
/// no file.
#[test]
fn list_tags_and_describe_bind_no_argument() {
    let rows: &[(&[&str], &str)] = &[
        (&["--list-tags"], "tags"),
        (&["--list-tags", "--args-file=missing.yaml"], "tags"),
        (&["--list-tags", "--tags=patch"], "tags"),
        (&["--list-tags", "--help"], "help"),
        (&["--version", "--list-tags"], "version"),
        (
            &["--list-tags=true"],
            "error: the option --list-tags takes no value",
        ),
        (
            &["r", "--list-tags", "--list-tags"],
            "error: the option --list-tags is given twice",
        ),
        (&["--describe", "--args-file=missing.yaml"], "description"),
        (&["--list-tags", "--describe"], "description"),
        (&["--describe", "--help"], "help"),
        (
            &["--describe=true"],
            "error: the option --describe takes no value",
        ),
        (
            &["--describe", "--describe"],
            "error: the option --describe is given twice",
        ),
    ];
    for (argv, want) in rows {
        assert!(bound(argv).starts_with(want), "{argv:?}: {}", bound(argv));
    }
    let tags = ["always", "patch"].map(str::to_owned);
    let argv = [OsString::from("--list-tags")];
    for (tags, want) in [(&tags[..], "always\npatch\n"), (&[], "")] {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let result = cli::arguments(&about(&params(), tags), &argv, &mut stdout, &mut stderr);
        assert_eq!(result, Err(exit::SUCCESS));
        assert_eq!((&*stdout, &*stderr), (want.as_bytes(), &b""[..]));
    }
}

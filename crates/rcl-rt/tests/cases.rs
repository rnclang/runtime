//! One case of a program of cases (conformance/README.md, "Starting a
//! case"): the request on standard input, the arguments in the typed
//! notation, the output in the same notation, and the exit statuses.

use std::ffi::OsString;
use std::io;

use rcl_rt::cli::case::{self, Request};
use rcl_rt::cli::secrets::Outside;
use rcl_rt::cli::{Parameter, exit};
use rcl_rt::engine::{Expr, Param, Program, Scenario, Sequence, Stop};
use rcl_rt::event::Position;
use rcl_rt::event::record::Sources;
use rcl_rt::event::text::Style;
use rcl_rt::host::scripted::Scripted;
use rcl_rt::secure::Wiped;
use rcl_rt::value::json::Json;
use rcl_rt::value::{Field, RecordType, StrRef, Type, Value};
use rcl_rt::{Code, EvalError, Pos};

static SERVER_FIELDS: [StrRef; 3] = [
    StrRef::new("host"),
    StrRef::new("port"),
    StrRef::new("zone"),
];
static SERVER: RecordType = RecordType::new("Server", &SERVER_FIELDS);

/// `type Server: host: string, port: int? = 80, zone?: string`.
fn server() -> Type {
    Type::Record(
        &SERVER,
        vec![
            Field {
                ty: Type::String,
                optional: false,
                default: None,
            },
            Field {
                ty: Type::Nullable(Box::new(Type::Int)),
                optional: false,
                default: Some(Value::int(80)),
            },
            Field {
                ty: Type::String,
                optional: true,
                default: None,
            },
        ],
    )
}

fn parameter(name: &str, ty: Type, default: Option<&str>) -> Parameter {
    Parameter {
        default: default.map(str::to_owned),
        ..Parameter::new(name, ty)
    }
}

fn scenario(params: Vec<Param>, slots: usize, output: Option<Expr>) -> Program {
    Program {
        positions: vec![Position::new("main.rcl", 1, 1)],
        scenario: Scenario {
            params,
            seq: Sequence {
                slots,
                steps: Vec::new(),
                handlers: Vec::new(),
                sessions: Vec::new(),
                output,
                sel: None,
            },
        },
    }
}

/// The cases of the program:
///
/// ```text
/// # 0
/// param data: bytes
/// param wait: duration = 1s
/// output: [data, wait]
///
/// # 1
/// param server: Server
/// output: server
///
/// # 2: no output
///
/// # 3
/// output: 9223372036854775807 + 1
///
/// # 4
/// secret token: string
/// output: len(token)
/// ```
fn load(case: usize) -> (Program, Vec<Parameter>) {
    match case {
        0 => (
            scenario(
                vec![
                    Param::new("data", 0),
                    Param::new("wait", 1).default(
                        Expr::new(Pos(0), |_, _| Ok(Value::duration(1_000_000_000))),
                        Vec::new(),
                    ),
                ],
                2,
                Some(Expr::new(Pos(0), |_, f| {
                    Ok(Value::list(vec![f.get(0, 0).clone(), f.get(0, 1).clone()]))
                })),
            ),
            vec![
                parameter("data", Type::Bytes, None),
                parameter("wait", Type::Duration, Some("1s")),
            ],
        ),
        1 => (
            scenario(
                vec![Param::new("server", 0)],
                1,
                Some(Expr::new(Pos(0), |_, f| Ok(f.get(0, 0).clone()))),
            ),
            vec![parameter("server", server(), None)],
        ),
        2 => (scenario(Vec::new(), 0, None), Vec::new()),
        3 => (
            scenario(
                Vec::new(),
                0,
                Some(Expr::new(Pos(0), |_, _| {
                    Err(Stop::Error(EvalError::new(
                        Code::INTEGER_OVERFLOW,
                        Pos(0),
                        "9223372036854775807 + 1 is outside the range of int",
                    )))
                })),
            ),
            Vec::new(),
        ),
        4 => (
            scenario(
                vec![Param::new("token", 0)],
                1,
                Some(Expr::new(Pos(0), |_, f| {
                    let token = f.get(0, 0).as_str().unwrap_or_default();
                    Ok(Value::int(i64::try_from(token.len()).unwrap_or(-1)))
                })),
            ),
            vec![Parameter::secret("token", Type::String)],
        ),
        other => panic!("the test asked for the case {other}"),
    }
}

/// The environment of the program: the variable of the secret `token`, and
/// no file, descriptor or terminal.
struct Environment;

impl Outside for Environment {
    fn var(&self, name: &str) -> Option<OsString> {
        (name == "RUNCIL_SECRET_token").then(|| OsString::from("s3cr3t"))
    }

    fn file(&self, _: &str) -> io::Result<Wiped> {
        Err(io::Error::from(io::ErrorKind::NotFound))
    }

    fn fd(&self, _: i32) -> io::Result<Wiped> {
        Err(io::Error::from(io::ErrorKind::NotFound))
    }

    fn prompt(&self, _: &str) -> Option<io::Result<Wiped>> {
        None
    }
}

/// Runs the program of five cases with the arguments and standard input.
fn run(argv: &[&str], input: &str) -> (i32, String, String) {
    let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
    let machine = Scripted::new("local", Vec::new());
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let status = case::run_with(
        "cases",
        5,
        &|case| {
            let (program, params) = load(case);
            (Sources::default(), program, params)
        },
        &argv,
        &mut input.as_bytes(),
        &machine,
        &Environment,
        &mut stdout,
        &mut stderr,
        Style::default(),
    );
    (
        status,
        String::from_utf8(stdout).unwrap(),
        String::from_utf8(stderr).unwrap(),
    )
}

#[test]
fn a_case_writes_its_output_in_the_typed_notation() {
    let rows: [(&str, &str); 8] = [
        (
            r#"{"case": 0, "args": {"data": {"$bytes": "AAE="}, "wait": {"$duration": "1m30s"}}}"#,
            r#"[{"$bytes":"AAE="},{"$duration":"1m30s"}]"#,
        ),
        // The default of a parameter that args leaves out.
        (
            r#"{"case": 0, "args": {"data": {"$bytes": ""}}}"#,
            r#"[{"$bytes":""},{"$duration":"1s"}]"#,
        ),
        // A reader accepts the form of parse[T] for a duration.
        (
            r#"{"args": {"data": {"$bytes": "/w=="}, "wait": {"$duration": "90s"}}, "case": 0}"#,
            r#"[{"$bytes":"/w=="},{"$duration":"1m30s"}]"#,
        ),
        (
            r#"{"case": 1, "args": {"server": {"zone": "eu", "port": null, "host": "db"}}}"#,
            r#"{"host":"db","port":null,"zone":"eu"}"#,
        ),
        (
            r#"{"case": 1, "args": {"server": {"host": "db", "port": {"$int": "8080"}}}}"#,
            r#"{"host":"db","port":8080}"#,
        ),
        // A missing field gets its default, as in an argument file.
        (
            r#"{"case": 1, "args": {"server": {"host": "db"}}}"#,
            r#"{"host":"db","port":80}"#,
        ),
        // A scenario without an output writes nothing.
        (r#"{"case": 2, "args": {}}"#, ""),
        // A secret comes from the environment, as in a run.
        (r#"{"case": 4, "args": {}}"#, "6"),
    ];
    for (input, output) in rows {
        let (status, stdout, stderr) = run(&["--events", "json"], input);
        assert_eq!(status, exit::SUCCESS, "{input}: {stderr}");
        let want = if output.is_empty() {
            String::new()
        } else {
            format!("{output}\n")
        };
        assert_eq!(stdout, want, "{input}");
        let end = stderr.lines().last().unwrap_or_default();
        assert!(
            end.contains(r#""event":"end""#) && end.contains(r#""status":"success""#),
            "{input}: {stderr}"
        );
    }
}

/// The error of a failed run is the `error` of the event `end`, and
/// standard output stays empty.
#[test]
fn a_failed_case_ends_with_its_error() {
    let (status, stdout, stderr) = run(&["--events=json"], r#"{"case": 3, "args": {}}"#);
    assert_eq!(status, exit::FAILED, "{stderr}");
    assert_eq!(stdout, "");
    let end = stderr.lines().last().unwrap_or_default();
    assert!(
        end.contains(r#""event":"end""#)
            && end.contains(r#""status":"failed""#)
            && end.contains(r#""code":"RCL4001""#),
        "{stderr}"
    );
}

/// Nothing runs: the exit status is 2, standard error names the problem,
/// and no event is written.
#[test]
fn a_request_that_cannot_run_is_a_usage_error() {
    let rows: [(&[&str], &str, &str); 15] = [
        (
            &["--secret-env=token=T"],
            r#"{"case": 4, "args": {}}"#,
            "cases: --secret-env is not an option of a program of cases: give a secret as the variable RUNCIL_SECRET_name\n",
        ),
        (
            &[],
            r#"{"case": 5, "args": {}}"#,
            "cases: the case 5 is not in the program, which has 5 cases\n",
        ),
        (
            &[],
            r#"{"case": 18446744073709551616, "args": {}}"#,
            "the case 18446744073709551616 is not an integer from 0",
        ),
        (
            &[],
            r#"{"case": -1, "args": {}}"#,
            "is not an integer from 0",
        ),
        (
            &[],
            r#"{"case": 1.0, "args": {}}"#,
            "is not an integer from 0",
        ),
        (
            &[],
            r#"{"case": "0", "args": {}}"#,
            "the case is not a number",
        ),
        (&[], r#"{"args": {}}"#, "the key case is missing"),
        (&[], r#"{"case": 2}"#, "the key args is missing"),
        (&[], r#"{"case": 2, "args": []}"#, "args is not an object"),
        (
            &[],
            r#"{"case": 2, "args": {}, "options": []}"#,
            "unknown key \"options\"",
        ),
        (&[], "", "cases: standard input: RCL6101"),
        (&[], r#"[0, {}]"#, "expected an object with case and args"),
        (
            &[],
            r#"{"case": 0, "args": {"data": "AAE=", "size": 1}}"#,
            "cases: args: data: RCL6103: expected bytes, found a string\n\
             cases: args: the scenario has no parameter \"size\"\n",
        ),
        (
            &[],
            r#"{"case": 1, "args": {"server": {"host": "db", "port": "80"}}}"#,
            "cases: args: server: RCL6103 at /port: expected int, found a string\n",
        ),
        (
            &["--events", "json", "--name=x"],
            r#"{"case": 2, "args": {}}"#,
            "cases: unknown option --name",
        ),
    ];
    for (argv, input, message) in rows {
        let (status, stdout, stderr) = run(argv, input);
        assert_eq!(status, exit::USAGE, "{input}: {stderr}");
        assert_eq!(stdout, "", "{input}");
        assert!(stderr.contains(message), "{input}: {stderr}");
        assert!(!stderr.contains(r#""event""#), "{input}: {stderr}");
    }
}

#[test]
fn a_required_parameter_needs_an_argument() {
    let rows: [(&str, &str); 7] = [
        (
            r#"{"case": 0, "args": {}}"#,
            "cases: the parameter data is required: give it with --data\n\
             Run cases --help for the options.\n",
        ),
        (
            r#"{"case": 1, "args": {"server": {}}}"#,
            "cases: args: server: the field host is missing\n",
        ),
        (
            r#"{"case": 1, "args": {"server": {"host": {"$unknown": true}}}}"#,
            "cases: args: server.host: {\"$unknown\":true} is not a value of the type string\n",
        ),
        (
            r#"{"case": 1, "args": {"server": {"host": "db", "zone": {"$redacted": true}}}}"#,
            "cases: args: server.zone: {\"$redacted\":true} is not a value of the type string\n",
        ),
        (
            r#"{"case": 0, "args": {"data": {"$missing": true}}}"#,
            "cases: args: data: {\"$missing\":true} is not a value of the type bytes\n",
        ),
        (
            r#"{"case": 1, "args": {"server": {"$unknown": true}}}"#,
            "cases: args: server: {\"$unknown\":true} is not a value of the type Server\n",
        ),
        (
            r#"{"case": 4, "args": {"token": "guess"}}"#,
            "cases: args: token is a secret, which args never gives\n",
        ),
    ];
    for (input, message) in rows {
        let (status, _, stderr) = run(&[], input);
        assert_eq!(status, exit::USAGE, "{input}: {stderr}");
        assert_eq!(stderr, message, "{input}");
    }
}

/// `--version` and `--help` read no standard input.
#[test]
fn version_and_help_read_no_input() {
    let (status, stdout, stderr) = run(&["--version"], "not read");
    assert_eq!(status, exit::SUCCESS, "{stderr}");
    assert_eq!(
        stdout,
        concat!("cases (Runcil runtime ", env!("CARGO_PKG_VERSION"), ")\n")
    );
    let (status, stdout, _) = run(&["--help"], "not read");
    assert_eq!(status, exit::SUCCESS);
    assert!(stdout.starts_with("Usage: cases [options]\n"), "{stdout}");
}

#[test]
fn a_request_holds_the_case_and_the_arguments() {
    let request = case::read_request(r#"{"args": {"b": 1, "a": null}, "case": 7}"#).unwrap();
    assert_eq!(
        request,
        Request {
            case: 7,
            args: vec![
                ("b".to_owned(), Json::Number("1".to_owned())),
                ("a".to_owned(), Json::Null),
            ],
        }
    );
}

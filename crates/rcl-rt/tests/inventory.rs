//! `--inventory` and `--limit` (inventory.md, sections 2 to 4): the cases of
//! `conformance/tool/inventory.yaml`, the errors of a file with their places,
//! and the forms of the options.

use std::ffi::OsString;
use std::fs;
use std::io;

use rcl_rt::Pos;
use rcl_rt::cli::case;
use rcl_rt::cli::secrets::System;
use rcl_rt::cli::{Bound, Input, Parameter, bind, exit, help, with_inventory};
use rcl_rt::engine::{Expr, Param, Program, Scenario, Sequence};
use rcl_rt::event::record::Sources;
use rcl_rt::event::text::Style;
use rcl_rt::func::{json, yaml};
use rcl_rt::host::scripted::Scripted;
use rcl_rt::value::{Field, RecordType, Type, Value, notation};

/// The type `Host` as the generator describes it.
fn host() -> Type {
    let field = |ty: &str, optional: bool, default: Option<Value>| Field {
        optional,
        default,
        ..Type::parse(ty).unwrap().into()
    };
    Type::Record(
        RecordType::leak(
            "core/Host",
            &["name", "address", "port", "user", "groups", "vars"],
        ),
        vec![
            field("string", false, None),
            field("string", true, None),
            Field {
                minimum: Some(1),
                maximum: Some(65535),
                ..field("int", false, Some(Value::int(22)))
            },
            field("string", true, None),
            field("list[string]", false, Some(Value::list(Vec::new()))),
            field("map[any]", false, Some(Value::map(Vec::new()).unwrap())),
        ],
    )
}

/// The type `Inventory`.
fn inventory() -> Type {
    Type::Record(
        RecordType::leak("core/Inventory", &["hosts"]),
        vec![Type::List(Box::new(host())).into()],
    )
}

fn params() -> Vec<Parameter> {
    let params = vec![
        Parameter::new("all", inventory()),
        Parameter {
            default: Some("1".to_owned()),
            ..Parameter::new("keep", Type::Int)
        },
    ];
    with_inventory(params)
}

/// Binds a command line where every file, and standard input, has the
/// content `text`. Gives the inventory in the notation of data files, or
/// the errors.
fn bound(argv: &[&str], text: &str) -> Result<String, String> {
    first(&params(), argv, text)
}

/// The same for the first of `params`.
fn first(params: &[Parameter], argv: &[&str], text: &str) -> Result<String, String> {
    let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
    let read = |input: Input<'_>| match input {
        Input::File("missing.yaml") => Err(io::Error::from(io::ErrorKind::NotFound)),
        _ => Ok(text.to_owned()),
    };
    match bind(params, &argv, &read) {
        Ok(Bound::Run(values, _)) => Ok(notation::write(values[0].as_ref().expect("a value"))),
        Ok(other) => panic!("expected a run, got {other:?}"),
        Err(errors) => Err(errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")),
    }
}

/// The names of the selected hosts.
fn names(hosts: &str) -> Vec<String> {
    let value = notation::read(hosts, &inventory()).unwrap();
    let hosts = value.as_record().unwrap().field("hosts").unwrap().clone();
    let name = |h: &Value| h.as_record()?.field("name")?.as_str().map(str::to_owned);
    hosts.as_list().unwrap().iter().filter_map(name).collect()
}

/// The value of a case without the marker of a map, which JSON does not have.
fn unmarked(value: &Value) -> Value {
    if let Some(items) = value.as_list() {
        return Value::list(items.iter().map(unmarked).collect());
    }
    let Some(map) = value.as_map() else {
        return value.clone();
    };
    match map.get("$map") {
        Some(inner) => unmarked(inner),
        None => {
            let entries = map.iter().map(|(k, v)| (Value::str(k), unmarked(v)));
            Value::map(entries.collect()).unwrap()
        }
    }
}

#[test]
fn the_conformance_cases() {
    let file = rcl_spec::dir().join("conformance/tool/inventory.yaml");
    let cases = yaml::decode(&fs::read_to_string(file).unwrap(), &Type::Any).unwrap();
    let cases = cases.as_map().unwrap().get("cases").unwrap().clone();
    let cases = cases.as_list().unwrap();
    assert!(cases.len() >= 13, "{} cases", cases.len());
    for case in cases {
        let case = case.as_map().unwrap();
        let text = |key: &str| case.get(key).and_then(Value::as_str);
        let name = text("name").unwrap();
        // The parameter, its type, and the file that gives its value.
        let (param, ty, file) = match text("source").unwrap() {
            "param inventory: Inventory\n" => ("inventory", inventory(), "inventory"),
            "param host: Host\n" => ("host", host(), "argsFile"),
            source => panic!("{name}: {source}"),
        };
        let argv: Vec<&str> = case
            .get("argv")
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap())
            .collect();
        let file = case.get(file).and_then(Value::as_map);
        let file = file.and_then(|f| f.get("text")?.as_str()).unwrap_or("");
        let params = with_inventory(vec![Parameter::new(param, ty.clone())]);
        let got = first(&params, &argv, file);
        match case.get("args") {
            Some(args) => {
                let want = args.as_map().unwrap().get(param).unwrap();
                let got = notation::read(&got.unwrap(), &ty).unwrap();
                let got = json::decode(&json::encode(&got), &Type::Any).unwrap();
                assert_eq!(got, unmarked(want), "{name}");
            }
            None => {
                assert_eq!(case.get("status"), Some(&Value::int(2)), "{name}");
                assert!(got.is_err(), "{name}: {got:?}");
            }
        }
    }
}

#[test]
fn every_error_of_the_file_has_its_place() {
    let rows = [
        (
            "values of another type",
            "hosts.yaml",
            "defaults: {port: x, user: ~}\nhosts:\n  web01: {user: 1.5, address: true, port: 0}\n  web02: []\n",
            "hosts.yaml:1:18: RCL6103 expected int, found a string\n\
             hosts.yaml:1:27: RCL6103 expected string, found null\n\
             hosts.yaml:3:17: RCL6103 expected string, found 1.5: put the value in quotes, as \"1.5\"\n\
             hosts.yaml:3:31: RCL6103 expected string, found true: put the value in quotes, as \"true\"\n\
             hosts.yaml:3:43: RCL6103 a port is a number from 1 to 65535\n\
             hosts.yaml:4:10: RCL6103 expected map[any], found an array",
        ),
        (
            "unknown keys",
            "hosts.yaml",
            "hosts:\n  é: {adress: x}\ngroup: {}\n",
            "hosts.yaml:2:3: \"é\" is no name of a host: a name holds ASCII letters, digits, \".\", \"-\" and \"_\", and at least one of them\n\
             hosts.yaml:2:7: RCL6103 the key \"adress\" is not one of address, port, user, groups, vars\n\
             hosts.yaml:3:1: RCL6103 the key \"group\" is not one of hosts, groups, defaults",
        ),
        (
            "names",
            "hosts.yaml",
            "hosts:\n  a: {groups: [\"!x\", b, b, a, 7]}\n  \"\": {}\ngroups:\n  a: {}\n",
            "hosts.yaml:2:16: \"!x\" is no name of a group: a name holds ASCII letters, digits, \".\", \"-\" and \"_\", and at least one of them\n\
             hosts.yaml:2:25: the host names b twice\n\
             hosts.yaml:2:28: a is the name of a host and of a group\n\
             hosts.yaml:2:31: RCL6103 expected string, found 7: put the value in quotes, as \"7\"\n\
             hosts.yaml:3:3: \"\" is no name of a host: a name holds ASCII letters, digits, \".\", \"-\" and \"_\", and at least one of them\n\
             hosts.yaml:5:3: a is the name of a host and of a group",
        ),
        (
            "values of vars",
            "hosts.yaml",
            "hosts:\n  a:\n    vars: {x: [.nan, {y: .inf}]}\n",
            "hosts.yaml:3:16: RCL6103 expected any, found a non-finite number\n\
             hosts.yaml:3:26: RCL6103 expected any, found a non-finite number",
        ),
        (
            "a value behind an alias has the place of the value",
            "hosts.yaml",
            "hosts:\n  a: &a {vars: {x: .nan}}\n  b: *a\n",
            "hosts.yaml:2:20: RCL6103 expected any, found a non-finite number",
        ),
        (
            "a key twice",
            "hosts.yaml",
            "hosts:\n  a: {}\n  a: {}\n",
            "hosts.yaml:3:3: RCL6102 the key \"a\" appears twice",
        ),
        (
            "two documents",
            "hosts.yaml",
            "hosts: {}\n---\nhosts: {}\n",
            "hosts.yaml:2:1: RCL6105 the stream holds more than one document",
        ),
        (
            "no hosts",
            "hosts.yaml",
            "groups: {}\n",
            "hosts.yaml:1:1: RCL6103 the key hosts is missing",
        ),
        (
            "an empty file",
            "hosts.yaml",
            "",
            "hosts.yaml:1:1: RCL6103 expected map[any], found null",
        ),
        (
            "JSON",
            "hosts.json",
            "{\n  \"hosts\": {\"é\": {}, \"a\": {\"port\": \"22\"}}\n}",
            "hosts.json:2:13: \"é\" is no name of a host: a name holds ASCII letters, digits, \".\", \"-\" and \"_\", and at least one of them\n\
             hosts.json:2:36: RCL6103 expected int, found a string",
        ),
        (
            "YAML with the name of a JSON file",
            "hosts.json",
            "{\"hosts\":\n  {a: 1}}",
            "hosts.json:2:4: RCL6101 expected a key in an object",
        ),
    ];
    for (name, path, text, want) in rows {
        let option = format!("--inventory={path}");
        assert_eq!(bound(&[&option], text), Err(want.to_owned()), "{name}");
    }
}

#[test]
fn a_limit_selects_and_excludes() {
    let file = "hosts:\n  c: {groups: [web, eu]}\n  a: {groups: [web]}\n  b: {groups: [db]}\n  d: {}\ngroups:\n  empty: {}\n";
    let rows: [(&[&str], &[&str]); 9] = [
        (&[], &["a", "b", "c", "d"]),
        (&["--limit", "d,web"], &["a", "c", "d"]),
        (&["--limit=web,a"], &["a", "c"]),
        (&["--limit=web,!eu"], &["a"]),
        (&["--limit=!eu,c"], &[]),
        (&["--limit=!web,!d"], &["b"]),
        (&["--limit=empty"], &[]),
        (&["--limit=empty,b"], &["b"]),
        (&["--limit=!empty"], &["a", "b", "c", "d"]),
    ];
    for (limit, want) in rows {
        let argv = [&["--inventory", "hosts.yaml"], limit].concat();
        assert_eq!(names(&bound(&argv, file).unwrap()), want, "{limit:?}");
    }
}

#[test]
fn errors_of_the_options() {
    let file = "hosts:\n  a: {}\n";
    let required = "the parameter all is required: give it with --inventory";
    let limit = "the option --limit needs --inventory";
    let rows: [(&[&str], &str); 12] = [
        (&[], required),
        (&["--limit=a"], &format!("{limit}\n{required}")),
        // The parameter has no option of its own.
        (
            &["--all=hosts.yaml"],
            &format!("unknown option --all\n{required}"),
        ),
        (
            &["--inventory"],
            &format!("the option --inventory needs a value\n{required}"),
        ),
        (
            &["--inventory=x", "--inventory=x"],
            "the option --inventory is given twice",
        ),
        (
            &["--inventory=x", "--limit=a", "--limit=a"],
            "the option --limit is given twice",
        ),
        (
            &["--inventory=missing.yaml"],
            "the inventory missing.yaml cannot be read: entity not found",
        ),
        (
            &["--inventory=x", "--limit=a,b,!,"],
            "--limit: \"b\" is no host and no group of x\n\
             --limit: an entry of the list has no name\n\
             --limit: an entry of the list has no name",
        ),
        (
            &["--inventory=x", "--limit="],
            "--limit: an entry of the list has no name",
        ),
        // The options of the wrapper (inventory.md, section 6).
        (
            &["--inventory=x", "--forks=2", "--max-failures=2"],
            "unknown option --forks\nunknown option --max-failures",
        ),
        (
            &["--inventory=x", "x"],
            "unexpected argument \"x\": the scenario has no primary parameter",
        ),
        (
            &["--inventory=x", "--keep=y"],
            "--keep: \"y\" is not a value of the type int",
        ),
    ];
    for (argv, want) in rows {
        assert_eq!(bound(argv, file), Err(want.to_owned()), "{argv:?}");
    }
}

#[test]
fn a_program_without_the_reader_refuses_the_option() {
    let params = vec![Parameter::new("all", inventory())];
    let argv = [OsString::from("--inventory=hosts.yaml")];
    let read = |_: Input<'_>| -> io::Result<String> { panic!("no file is read") };
    let errors = bind(&params, &argv, &read).unwrap_err();
    assert_eq!(
        errors[0].to_string(),
        "the option --inventory is not supported: the program was built without the \
         reader of inventory files"
    );
}

#[test]
fn a_hyphen_reads_yaml_from_standard_input() {
    let argv: Vec<OsString> = vec!["--inventory".into(), "-".into()];
    let read = |input: Input<'_>| {
        assert_eq!(input, Input::Stdin);
        Ok("hosts: {a: {port: 0}}".to_owned())
    };
    let errors = bind(&params(), &argv, &read).unwrap_err();
    assert_eq!(
        errors[0].message,
        "-:1:19: RCL6103 a port is a number from 1 to 65535"
    );
}

#[test]
fn neither_an_argument_file_nor_a_positional_argument_gives_the_hosts() {
    let argv: Vec<OsString> = vec!["--args-file=args.yaml".into()];
    let errors = bind(&params(), &argv, &|_| Ok("all: {hosts: []}\n".to_owned())).unwrap_err();
    let first = "the argument file args.yaml: /all: --inventory gives the parameter all its hosts, and an argument file never does";
    assert_eq!(errors[0].message, first);
    let mut params = params();
    params[0].primary = true;
    let errors = bind(&params, &["hosts.yaml".into()], &|_| {
        panic!("nothing is read")
    });
    let errors = errors.unwrap_err();
    let first = "the argument of all: --inventory gives the parameter all its hosts";
    assert_eq!(errors[0].message, first);
}

#[test]
fn the_help_names_both_options() {
    let mut params = params();
    params[0].doc = Some("The hosts to update.".to_owned());
    let text = help("update", &params);
    let want = "\nParameters:\n  --inventory <path>  (required)\n      The hosts to update.\n  --keep <int>  (default: 1)\n";
    assert!(text.contains(want), "{text}");
    assert!(text.contains("\n  --limit <list>  "), "{text}");
    assert!(!help("update", &params[1..]).contains("--limit"));
}

/// A program of cases gets the hosts from its command line and the other
/// arguments from its input.
#[test]
fn a_case_takes_the_options() {
    let dir = std::env::temp_dir().join(format!("rcl-inventory-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let file = dir.join("hosts.yaml");
    fs::write(&file, "hosts:\n  a: {}\n  b: {}\n").unwrap();
    let load = |_: usize| {
        let param = |name: &str, slot| Param {
            name: name.to_owned(),
            secret: false,
            slot,
            default: None,
            reads: Vec::new(),
        };
        let sum = Expr::new(Pos(0), |_, f| {
            let hosts = f.get(0, 0).as_record().unwrap().field("hosts").unwrap();
            let hosts = i64::try_from(hosts.as_list().unwrap().len()).unwrap();
            Ok(Value::int(hosts + f.get(0, 1).as_int().unwrap()))
        });
        let program = Program {
            positions: Vec::new(),
            scenario: Scenario {
                params: vec![param("all", 0), param("keep", 1)],
                seq: Sequence::new(2, Vec::new()).output(sum),
            },
        };
        let mut params = params();
        params[1].default = None;
        (Sources::default(), program, params)
    };
    let run = |argv: &[&str], input: &str| {
        let argv: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let status = case::run_with(
            "cases",
            1,
            &load,
            &argv,
            &mut input.as_bytes(),
            &Scripted::new("no process runs", Vec::new()),
            &System::default(),
            &mut stdout,
            &mut stderr,
            Style::default(),
        );
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (status, text(stdout), text(stderr))
    };
    let path = format!("--inventory={}", file.display());
    let input = r#"{"case": 0, "args": {"keep": 10}}"#;
    let (status, stdout, stderr) = run(&[&path], input);
    assert_eq!((status, &*stdout), (exit::SUCCESS, "12\n"), "{stderr}");
    // An option of a parameter wins over the input.
    let (status, stdout, stderr) = run(&[&path, "--limit=b", "--keep=20"], input);
    assert_eq!((status, &*stdout), (exit::SUCCESS, "21\n"), "{stderr}");
    let (status, _, stderr) = run(&["--inventory=-"], input);
    assert_eq!(status, exit::USAGE);
    assert!(stderr.contains("standard input holds the case"), "{stderr}");
    let (status, _, stderr) = run(&[], input);
    assert_eq!(status, exit::USAGE);
    assert!(stderr.contains("the parameter all is required"), "{stderr}");
    fs::remove_dir_all(&dir).unwrap();
}

/// The object that `runcil` writes for an inventory of Ansible with the text
/// `text` and with web1 to web3 as the hosts of the play.
fn converted(text: &str) -> String {
    converted_plays(text, r#"["web1","web2","gone"]"#, "[]", "[]")
}

/// The same for the hosts `hosts` of the plays `plays`, of which `local` are
/// this machine.
fn converted_plays(text: &str, hosts: &str, local: &str, plays: &str) -> String {
    let text = Value::str(text);
    let text = json::encode(&text);
    format!(
        r#"{{"path":"hosts.ini","text":{text},"places":[[1,"hosts.ini",1],[2,"hosts.ini",7],[4,"group_vars/web.yml",3],[5,"hosts.ini",9]],"hosts":{hosts},"local":{local},"plays":{plays}}}"#
    )
}

#[test]
fn a_converted_inventory() {
    let text = "hosts:\n  web1:\n    vars:\n      port: 1\n  web2: {}\n  db: {groups: [data]}\n";
    let file = converted(text);
    let names = |argv: &[&str]| {
        let argv = [&["--runcil:inventory=7"], argv].concat();
        bound(&argv, &file).map(|hosts| names(&hosts))
    };
    let all = Ok(vec!["web1".to_owned(), "web2".to_owned()]);
    assert_eq!(names(&[]), all);
    // The play does not select db, so the limit finds the host and the group,
    // and selects nothing with them.
    assert_eq!(names(&["--limit=db"]), Ok(vec![]));
    assert_eq!(names(&["--limit=!data"]), all);
    let unknown = "--limit: \"gone\" is no host and no group of hosts.ini";
    assert_eq!(names(&["--limit=gone"]), Err(unknown.to_owned()));
}

/// A play on this machine has the host `localhost`, also if the inventory
/// does not name it (inventory.md, section 8.4).
#[test]
fn a_converted_inventory_with_several_plays() {
    let hosts = r#"["localhost","web1"]"#;
    let plays = r#"[{"hosts":["web1"],"params":["release"]},{"hosts":["localhost"],"params":[]}]"#;
    let names = |text: &str, argv: &[&str]| {
        let file = converted_plays(text, hosts, r#"["localhost"]"#, plays);
        let argv = [&["--runcil:inventory=7"], argv].concat();
        bound(&argv, &file).map(|hosts| names(&hosts))
    };
    let of = |hosts: &[&str]| Ok(hosts.iter().map(|&h| h.to_owned()).collect::<Vec<_>>());
    let text = "hosts:\n  web1: {groups: [web]}\n  web2: {}\n";
    assert_eq!(names(text, &[]), of(&["localhost", "web1"]));
    assert_eq!(names(text, &["--limit=localhost"]), of(&["localhost"]));
    assert_eq!(names(text, &["--limit=web"]), of(&["web1"]));
    assert_eq!(names(text, &["--limit=!localhost"]), of(&["web1"]));
    // One that the file has stands there once.
    let text = "hosts:\n  localhost: {}\n  web1: {}\n";
    assert_eq!(names(text, &[]), of(&["localhost", "web1"]));
    // A name cannot be both, or --limit would select two things with it.
    let text = "hosts:\n  web1: {groups: [localhost]}\n";
    let error = names(text, &[]).unwrap_err();
    let both = "localhost is the name of a group, and a play on this machine has it as a host";
    assert!(error.ends_with(both), "{error}");
}

#[test]
fn errors_of_a_converted_inventory() {
    let twice = "the option --runcil:inventory is given twice";
    let number = "the option --runcil:inventory needs the number of a descriptor";
    let required = "the parameter all is required: give it with --inventory";
    let layout = "the converted inventory has another layout: runcil and the program do not fit \
                  together";
    let good = converted("hosts: {}\n");
    let rows: [(&[&str], &str, String); 12] = [
        (
            &["--runcil:inventory"],
            &good,
            format!("{number}\n{required}"),
        ),
        (
            &["--runcil:inventory=x"],
            &good,
            format!("{number}\n{required}"),
        ),
        // The standard descriptors belong to the scenario.
        (
            &["--runcil:inventory=2"],
            &good,
            format!("{number}\n{required}"),
        ),
        (
            &["--runcil:inventory=7", "--runcil:inventory=8"],
            &good,
            twice.to_owned(),
        ),
        (
            &["--runcil:inventory=7", "--inventory=x"],
            "hosts: {}\n",
            "the option --runcil:inventory takes the place of --inventory".to_owned(),
        ),
        (&["--runcil:inventory=7"], "hosts: {}\n", layout.to_owned()),
        (
            &["--runcil:inventory=7"],
            r#"{"path":"a","text":"hosts: {}","places":[[1,"a"]],"hosts":[],"local":[],"plays":[]}"#,
            layout.to_owned(),
        ),
        // No list is not an empty one.
        (
            &["--runcil:inventory=7"],
            r#"{"path":"a","text":"hosts: {}","places":[],"hosts":null,"local":[],"plays":[]}"#,
            layout.to_owned(),
        ),
        (
            &["--runcil:inventory=7"],
            r#"{"path":"a","text":"hosts: {}","places":{},"hosts":[],"local":[],"plays":[]}"#,
            layout.to_owned(),
        ),
        // That of a runcil that knows one play only.
        (
            &["--runcil:inventory=7"],
            r#"{"path":"a","text":"hosts: {}","places":[],"hosts":[]}"#,
            layout.to_owned(),
        ),
        (
            &["--runcil:inventory=7"],
            r#"{"path":"a","text":"hosts: {}","places":[],"hosts":[],"local":[],"plays":[["a"]]}"#,
            layout.to_owned(),
        ),
        // An error in a line has the place from which the line comes.
        (
            &["--runcil:inventory=7"],
            &converted("hosts:\n  web1:\n    groups: []\n    port: x\n"),
            String::new(),
        ),
    ];
    for (argv, text, want) in rows {
        let got = bound(argv, text).unwrap_err();
        match &*want {
            "" => assert!(got.starts_with("group_vars/web.yml:3:1: RCL"), "{got}"),
            want => assert_eq!(got, want, "{argv:?}"),
        }
    }
}

#[test]
fn a_program_without_hosts_has_no_converted_inventory() {
    let params = [Parameter::new("keep", Type::Int)];
    assert_eq!(
        first(&params, &["--runcil:inventory=7", "--keep=1"], ""),
        Err("unknown option --runcil:inventory".to_owned())
    );
}

/// An inventory file of a person that `runcil` passes on, for the hosts of a
/// play: the places are its own.
#[test]
fn an_inventory_file_with_the_hosts_of_a_play() {
    let file = |path: &str, text: &str| {
        let text = json::encode(&Value::str(text));
        format!(
            r#"{{"path":"{path}","text":{text},"places":[],"hosts":["a"],"local":[],"plays":[]}}"#
        )
    };
    let argv = ["--runcil:inventory=7"];
    let yaml = file("hosts.yaml", "hosts:\n  a: {}\n  b: {}\n");
    assert_eq!(names(&bound(&argv, &yaml).unwrap()), ["a"]);
    let json = r#"{"hosts": {"a": {"vars": {"tab": "\t"}}, "b": {}}}"#;
    assert_eq!(
        names(&bound(&argv, &file("hosts.json", json)).unwrap()),
        ["a"]
    );
    let wrong = file("hosts.yaml", "hosts:\n  a: {port: x}\n");
    let error = bound(&argv, &wrong).unwrap_err();
    assert!(error.starts_with("hosts.yaml:2:13: RCL6103"), "{error}");
    let wrong = file("hosts.json", "{\"hosts\": {a: {}}}");
    let error = bound(&argv, &wrong).unwrap_err();
    assert!(error.starts_with("hosts.json:1:12: RCL"), "{error}");
}

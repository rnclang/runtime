//! Scalar and collection options of a compiled scenario (tool.md).

use rcl_rt::cli::{Bound, Input, Parameter, bind, help};
use rcl_rt::value::{Type, Value, notation};
use std::ffi::OsString;

fn parameter(ty: &str) -> Parameter {
    Parameter::new("label", Type::parse(ty).unwrap())
}

fn parse(ty: &str, argv: &[&str]) -> Result<Value, String> {
    let args: Vec<_> = argv.iter().map(OsString::from).collect();
    let read = |input: Input<'_>| {
        assert_eq!(input, Input::File("labels.yaml"));
        Ok("label: {file: old, env: dev}\n".to_owned())
    };
    match bind(&[parameter(ty)], &args, &read) {
        Ok(Bound::Run(mut bound, _)) => Ok(bound.remove(0).expect("a supplied value")),
        Err(errors) => Err(errors
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")),
        other => panic!("expected a run, got {other:?}"),
    }
}

#[test]
fn one_map_entry_per_option_replaces_the_file_as_a_whole() {
    let cases: &[(&str, &[&str], &str)] = &[
        (
            "map[string]",
            &["--label", "env=prod", "--label=tier=web"],
            r#"{"$map":{"env":"prod","tier":"web"}}"#,
        ),
        (
            "map[string]",
            &["--label", "query=a=b", "--label=empty="],
            r#"{"$map":{"empty":"","query":"a=b"}}"#,
        ),
        (
            "map[string]",
            &["--label", "env=prod", "--label", "Env=test"],
            r#"{"$map":{"Env":"test","env":"prod"}}"#,
        ),
        (
            "map[int]",
            &["--label", "disk=10", "--label=cpu=-2"],
            r#"{"$map":{"cpu":-2,"disk":10}}"#,
        ),
        (
            "map[bool?]?",
            &["--label=flag=false"],
            r#"{"$map":{"flag":false}}"#,
        ),
        (
            "map[string]",
            &["--label=env=prod", "--args-file=labels.yaml"],
            r#"{"$map":{"env":"prod"}}"#,
        ),
    ];
    for &(ty, argv, want) in cases {
        let got = parse(ty, argv).unwrap();
        assert_eq!(notation::write(&got), want, "{argv:?}");
    }
}

#[test]
fn a_bad_entry_reports_the_option_and_the_key() {
    for second in ["env=prod", "env=test"] {
        let error = parse("map[string]", &["--label=env=prod", "--label", second]).unwrap_err();
        assert!(
            error.contains("--label") && error.contains("env") && error.contains("twice"),
            "{error}"
        );
    }
    let errors = parse(
        "map[int]",
        &[
            "--label=cpu=x",
            "--label=cpu=1",
            "--label=disk",
            "--label=ram=y",
        ],
    )
    .unwrap_err();
    assert_eq!(errors.lines().count(), 4, "{errors}");
    for key in ["cpu", "disk", "ram", "twice"] {
        assert!(errors.contains(key), "{errors}");
    }
    assert!(errors.lines().all(|l| l.contains("--label")));
}

#[test]
fn command_line_scalars_use_the_language_parser() {
    for (ty, source) in [
        ("float", "2.5"),
        ("float?", "1.2e3"),
        ("datetime", "2025-01-02T03:04:05Z"),
        ("duration", "1h30m"),
    ] {
        let actual = parse(ty, &["--label", source]).unwrap();
        let wanted = rcl_rt::func::conversion::parse(
            rcl_rt::Pos::NONE,
            source,
            &Type::parse(ty.trim_end_matches('?')).unwrap(),
        )
        .unwrap();
        assert_eq!(actual, wanted);
    }
    assert_eq!(
        parse("list[float]", &["--label=1.5", "--label=-2.5"]).unwrap(),
        Value::list(vec![
            Value::float(1.5).unwrap(),
            Value::float(-2.5).unwrap()
        ])
    );
    for (ty, text) in [
        ("float", "NaN"),
        ("datetime", "yesterday"),
        ("int?", "null"),
        ("map[int?]", "k=null"),
    ] {
        assert!(parse(ty, &["--label", text]).is_err(), "{ty} {text}");
    }
    for ty in ["map[list[int]]", "bytes", "list[any]", "list[map[string]]?"] {
        let error = parse(ty, &["--label=a=b"]).unwrap_err();
        assert!(error.contains("argument file"), "{ty}: {error}");
        assert!(help("app", &[parameter(ty)]).contains("argument file only"));
    }
    assert!(help("app", &[parameter("map[int]")]).contains("key=value"));
}

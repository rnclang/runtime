//! The functions of the group "Strings" (values.md, section 2), with the
//! rows of the specification and of the evaluate cases `text.yaml`.

use rcl_value::func::text;
use rcl_value::value::Value;
use rcl_value::{Code, Pos};

const AT: Pos = Pos(7);

fn s(t: &str) -> Value {
    Value::str(t)
}

type Unary = fn(&Value) -> Value;
type Binary = fn(&Value, &Value) -> Value;

fn strs(items: &[&str]) -> Value {
    Value::list(items.iter().map(|t| Value::str(t)).collect())
}

#[test]
fn white_space_and_case() {
    let rows: [(Unary, &str, &str); 7] = [
        (text::trim, "\t\n\x0C\r a \n", "a"),
        (text::trim, "\u{A0}a\u{B}", "\u{A0}a\u{B}"),
        (text::trim, "\u{FEFF} a", "\u{FEFF} a"),
        (text::trim, "", ""),
        (text::trim, " \t ", ""),
        (text::lower, "ABZ\u{C9}z", "abz\u{C9}z"),
        (text::upper, "abz\u{E9}Z\u{DF}", "ABZ\u{E9}Z\u{DF}"),
    ];
    for (function, input, want) in rows {
        assert_eq!(function(&s(input)), s(want), "{input:?}");
    }
}

#[test]
fn lines() {
    let rows: [(&str, &[&str]); 8] = [
        ("a\nb\n", &["a", "b"]),
        ("a\r\n\r\nb", &["a", "", "b"]),
        ("a\rb", &["a\rb"]),
        ("", &[]),
        ("\n", &[""]),
        ("a\r", &["a\r"]),
        ("a\r\n", &["a"]),
        ("\n\na", &["", "", "a"]),
    ];
    for (input, want) in rows {
        assert_eq!(text::lines(&s(input)), strs(want), "{input:?}");
    }
}

#[test]
fn split_and_join() {
    let rows: [(&str, &str, &[&str]); 6] = [
        ("a,,b", ",", &["a", "", "b"]),
        (",a,", ",", &["", "a", ""]),
        ("", ",", &[""]),
        ("aaa", "aa", &["", "a"]),
        ("a\u{1F600}b", "\u{1F600}", &["a", "b"]),
        ("abc", "x", &["abc"]),
    ];
    for (input, separator, want) in rows {
        assert_eq!(
            text::split(AT, &s(input), &s(separator)).unwrap(),
            strs(want),
            "{input:?}"
        );
    }
    assert_eq!(text::join(&strs(&["a", "b"]), &s("-")), s("a-b"));
    assert_eq!(text::join(&strs(&[]), &s(",")), s(""));
    assert_eq!(text::join(&strs(&["a"]), &s(",")), s("a"));
}

#[test]
fn replace_and_search() {
    let rows = [
        ("aaa", "aa", "b", "ba"),
        ("abab", "ab", "", ""),
        ("abc", "x", "y", "abc"),
        ("e\u{301}", "\u{301}", "!", "e!"),
    ];
    for (input, old, new, want) in rows {
        assert_eq!(
            text::replace(AT, &s(input), &s(old), &s(new)).unwrap(),
            s(want),
            "{input:?}"
        );
    }
    let tests: [(Binary, &str, &str, bool); 7] = [
        (text::contains, "abc", "", true),
        (text::contains, "abc", "bc", true),
        (text::contains, "abc", "ac", false),
        (text::starts_with, "abc", "b", false),
        (text::starts_with, "abc", "", true),
        (text::ends_with, "abc", "bc", true),
        (text::ends_with, "", "", true),
    ];
    for (function, input, part, want) in tests {
        assert_eq!(
            function(&s(input), &s(part)),
            Value::bool(want),
            "{input:?} {part:?}"
        );
    }
}

/// An empty separator and an empty `old` are RCL4005 at the position of
/// the call.
#[test]
fn empty_separators() {
    let errors = [
        text::split(AT, &s("a"), &s("")).unwrap_err(),
        text::replace(AT, &s("a"), &s(""), &s("b")).unwrap_err(),
    ];
    for e in errors {
        assert_eq!((e.code, e.pos), (Code::INVALID_ARGUMENT, AT), "{e:?}");
    }
}

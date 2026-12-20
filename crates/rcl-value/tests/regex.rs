//! The functions of the group "Regular expressions" (values.md, section
//! 14), with the rows of the specification and of the evaluate cases
//! `regex.yaml`.

use rcl_value::func::regex;
use rcl_value::value::Value;
use rcl_value::{Code, EvalError, Pos};

const AT: Pos = Pos(7);

fn s(t: &str) -> Value {
    Value::str(t)
}

fn strs(items: &[&str]) -> Value {
    Value::list(items.iter().map(|t| Value::str(t)).collect())
}

fn matches(text: &str, pattern: &str) -> Result<Value, EvalError> {
    regex::matches(AT, &s(text), &s(pattern))
}

#[test]
fn matches_rows() {
    let rows = [
        // regex.yaml, case "matches"
        ("a\n", "^a$", false),
        ("a\nb", "(?m)^b$", true),
        ("a\nb", "^b$", false),
        ("a\nc", "a.c", false),
        ("a\nc", "(?s)a.c", true),
        ("STRAsse", "(?i)straSSE", true),
        ("\u{212A}", "(?i)k", false),
        ("BX", "(?i)[a-c]x", true),
        ("\u{665}", r"\d", false),
        ("\u{E9}", r"\w", false),
        ("\u{A0}", r"\s", false),
        ("\u{B}", r"\s", false),
        ("a foo.", r"\bfoo\b", true),
        ("afoo", r"\bfoo\b", false),
        ("fo", r"\Bo", true),
        ("1", r"[^\d]", false),
        ("a-b.c@", r"[\w.-]+@", true),
        ("\u{1F600}", "^.$", true),
        ("A\u{1F600}", r"\x41\x{1F600}", true),
        ("aab", "a{2,3}b", true),
        ("aaa", "^a{2}$", false),
        ("abc", "(a|ab)c", true),
        ("abba", "^(?:a|b)+$", true),
        ("]", r"[\]]", true),
        ("b", r"[a\-z]", false),
        ("-", "[-a]", true),
        ("", "", true),
        // The translation, where regex-lite alone would differ.
        ("\u{E9}a", r"\ba", true),
        ("<", r"\<", true),
        (">", r"^\>$", true),
        ("a", r"[^\s\S]", false),
        ("a", r"^[^\s\S]*a$", true),
        ("\u{B}", r"\S", true),
        ("\u{C}", r"\s", true),
        ("x", r"(?i)[^X]", false),
        ("K", "(?i)[^a-z]", false),
        ("\u{E9}", "(?i)\u{C9}", false),
        ("a\r\nb", "(?m)a$", false),
        ("a\nb", "(?ms)a$.^b", true),
        ("\n", "(?m)^$", true),
        ("a+b", r"a\+b", true),
        ("\t\u{B}", r"\t\v", true),
        ("ab", "(?:)a", true),
        ("aaa", "^a{2,}$", true),
        ("a", "^a{0}$", false),
        ("", "^(a?)?$", true),
        ("!", "[!--]", true),
        ("\u{D7FF}\u{E000}", r"^[\x{D7FF}-\x{E000}]+$", true),
    ];
    for (text, pattern, want) in rows {
        assert_eq!(
            matches(text, pattern),
            Ok(Value::bool(want)),
            "{text:?} {pattern:?}"
        );
    }
}

/// The examples of values.md, section 14.2, and the other cases of
/// `regex.yaml` that are not errors.
#[test]
fn find_replace_split() {
    let find = |t: &str, p: &str| regex::find(AT, &s(t), &s(p)).unwrap();
    let find_all = |t: &str, p: &str| regex::find_all(AT, &s(t), &s(p)).unwrap();
    let replace = |t: &str, p: &str, r: &str| regex::replace(AT, &s(t), &s(p), &s(r)).unwrap();
    let split = |t: &str, p: &str| regex::split(AT, &s(t), &s(p)).unwrap();
    let list = |items: &[&[&str]]| Value::list(items.iter().map(|i| strs(i)).collect());

    assert_eq!(
        find("nginx/1.26.0", r"([0-9]+)\.([0-9]+)"),
        strs(&["1.26", "1", "26"])
    );
    assert_eq!(find_all("a1b22", "[0-9]+"), list(&[&["1"], &["22"]]));
    assert_eq!(replace("abxd", "x*", "-"), s("-a-b-d-"));
    assert_eq!(
        replace("2026-03-01", r"(\d+)-(\d+)-(\d+)", "$3.$2.$1"),
        s("01.03.2026")
    );
    assert_eq!(split("a  b \t c", r"\s+"), strs(&["a", "b", "c"]));

    assert_eq!(find("abcd", "(ab|a)(bcd|c)?"), strs(&["abc", "ab", "c"]));
    assert_eq!(find_all("<a><b>", "<.+?>"), list(&[&["<a>"], &["<b>"]]));
    assert_eq!(find_all("<a><b>", "<.+>"), list(&[&["<a><b>"]]));
    assert_eq!(
        find_all("ab", "(a)|(b)"),
        list(&[&["a", "a", ""], &["b", "", "b"]])
    );
    assert_eq!(find_all("abc", r"(\w)+"), list(&[&["abc", "c"]]));
    assert_eq!(find_all("aab", "a*"), list(&[&["aa"], &[""]]));
    assert_eq!(replace("ab", "(a)(b)", "${2}1$$$0"), s("b1$ab"));
    assert_eq!(split(",a,,b,", ","), strs(&["", "a", "", "b", ""]));
    assert_eq!(split("ab", "x*"), strs(&["ab"]));
    assert_eq!(split("", ","), strs(&[""]));
    assert_eq!(find("a", "b"), Value::MISSING);

    // Empty matches between characters that take more than one byte.
    assert_eq!(replace("\u{E9}\u{1F600}", "", "-"), s("-\u{E9}-\u{1F600}-"));
    assert_eq!(find_all("", "x*"), list(&[&[""]]));
    assert_eq!(replace("abc", "(x)", "$1$$"), s("abc"));
    assert_eq!(replace("ab", "(x)?b", "[$1]"), s("a[]"));
    assert_eq!(replace("aaa", "a", "${0}${00}"), s("aaaaaa"));
    assert_eq!(find_all("aba", "(?i)A"), list(&[&["a"], &["a"]]));
}

#[test]
fn escape() {
    let text = r"a.b*c[d]{2}(^$|\)+?-";
    let escaped = r"a\.b\*c\[d\]\{2\}\(\^\$\|\\\)\+\?-";
    assert_eq!(regex::escape(&s(text)), s(escaped));
    assert_eq!(matches(text, escaped), Ok(Value::bool(true)));
    assert_eq!(
        matches("axb", regex::escape(&s("a.b")).as_str().unwrap()),
        Ok(Value::bool(false))
    );
}

/// Patterns outside the subset are RCL4011 at the position of the call,
/// also those that regex-lite accepts.
#[test]
fn patterns_outside_the_subset() {
    let rows = [
        // regex.yaml
        "(",
        "a)",
        "[a",
        "a**",
        "a{2}{3}",
        "^*",
        "(a*)*",
        "(a|)+",
        "(?=a)",
        "(?<n>a)",
        "(?P<n>a)",
        "a(?i)b",
        r"\pL",
        "[[:alpha:]]",
        r"\A",
        r"\z",
        r"\Qa\E",
        "a*+",
        r"\1",
        "[b-a]",
        "a{3,2}",
        "a{1001}",
        r"\y",
        "{",
        "a{,2}",
        "]",
        r"[a-\d]",
        r"\b+",
        "\\",
        // more
        "(?i:a)",
        "(?i",
        "(?x)a",
        "a(?m)",
        "(?:a",
        "[]",
        "[^]",
        "[a^]",
        "[a-c-e]",
        r"[\b]",
        "[a-]]",
        r"\x4",
        r"\x{}",
        r"\x{1234567}",
        r"\x{D800}",
        r"\x{110000}",
        r"\xg0",
        "a{",
        "a{1",
        "a{1,",
        "a{x}",
        "a???",
        "a{2}*",
        "$+",
        "(^)*",
        "(a?)+",
        "(?:)*",
        "(a{0})+",
        "(a?){2}",
        "()+",
        r"\e",
        r"\h",
        "}",
        "*",
        "+a",
        "?",
        r"\_\B?",
        // additions.yaml: the counts of nested repetitions multiply to more
        // than 1000.
        "(?:a{1000}){1000}",
        "(?:a{2,}){501}",
        "(?:a{1,11}){100}",
        // more
        "((a{2}){2}){251}",
        "(?:a{10}|b{101}){10}",
        "(?:a{10}b{101}){10}",
        "(?:(?:a{1000}){0}){2}",
        "(?:(?:a{1000}){1}){2}",
        "(?:(?:a{1000})?){2}",
        "(?:(?:a{1000})+){2}",
    ];
    for pattern in rows {
        let e = matches("a", pattern).expect_err(pattern);
        assert_eq!(
            (e.code, e.pos),
            (Code::INVALID_COMPUTED_PATTERN, AT),
            "{pattern:?} {e:?}"
        );
        assert_eq!(e.code.name(), "InvalidComputedPattern");
    }
    // The same check in every function that takes a pattern.
    let p = s("(");
    for e in [
        regex::find(AT, &s("a"), &p),
        regex::find_all(AT, &s("a"), &p),
        regex::replace(AT, &s("a"), &p, &s("")),
        regex::split(AT, &s("a"), &p),
    ] {
        assert_eq!(e.unwrap_err().code, Code::INVALID_COMPUTED_PATTERN);
    }
}

/// A pattern of 1000 characters is accepted (values.md, section 14.3).
#[test]
fn long_patterns() {
    let nested = format!("{}a{}", "(".repeat(499), ")".repeat(499));
    assert_eq!(nested.chars().count(), 999);
    assert_eq!(matches("a", &nested), Ok(Value::bool(true)));
    let wide = "[a-z]".repeat(200);
    assert_eq!(matches(&"q".repeat(200), &wide), Ok(Value::bool(true)));
    // A pattern whose program is larger than this implementation compiles
    // is RCL4012.
    let e = matches("a", &r"\W{1000}".repeat(1000)).unwrap_err();
    assert_eq!((e.code, e.pos), (Code::LIMIT_EXCEEDED, AT), "{e:?}");
}

/// Nested counted repetitions whose counts multiply to 1000 at most are in
/// the subset (values.md, section 14.1). The other side of the limit is in
/// `patterns_outside_the_subset`.
#[test]
fn nested_repetitions() {
    let a1000 = "a".repeat(1000);
    let rows = [
        // additions.yaml
        ("a", "^(?:a{10}){100}$", false),
        // more
        (a1000.as_str(), "^(?:a{10}){100}$", true),
        (a1000.as_str(), "^(?:a{2,}){500}$", true),
        (a1000.as_str(), "^(?:(?:a{2}){1,10}){50}$", true),
        ("b", "^(?:(?:a{1000}){0}b){1}$", true),
        ("ab", "^(?:a{1000}|a)(?:b{1000}|b)$", true),
        ("ab", "^(?:a{1000}b{1}){0,1}ab$", true),
        ("aa", "^(?:a+){1000}$", false),
        (a1000.as_str(), "^(?:a+){1000}$", true),
        ("aa", "^(?:a{1000})+$", false),
    ];
    for (text, pattern, want) in rows {
        assert_eq!(matches(text, pattern), Ok(Value::bool(want)), "{pattern:?}");
    }
}

/// A replacement with a `$` that is not valid, or with a group that the
/// pattern does not have, is RCL4005 at the position of the call, whether
/// the pattern matches or not.
#[test]
fn replacements_that_are_not_valid() {
    let rows = [
        "$",
        "$a",
        "$2",
        "${1",
        "${x}",
        "${9}",
        "${}",
        "a$",
        "${99999999999999999999}",
    ];
    for text in ["a", "b"] {
        for replacement in rows {
            let e =
                regex::replace(AT, &s(text), &s("(a)"), &s(replacement)).expect_err(replacement);
            assert_eq!(
                (e.code, e.pos),
                (Code::INVALID_ARGUMENT, AT),
                "{replacement:?}"
            );
        }
    }
}

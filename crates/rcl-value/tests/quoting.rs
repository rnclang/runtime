//! Quoting, escaping and versions (values.md, sections 15.1 and 15.2), with
//! the rows of the evaluate cases `text.yaml`.

use rcl_value::func::{quote, version};
use rcl_value::value::Value;
use rcl_value::{Code, Pos};

const AT: Pos = Pos(3);

fn s(t: &str) -> Value {
    Value::str(t)
}

#[test]
fn escaping() {
    // text.yaml, "escaping"
    let t = s("a'b \"<&>\" $x \\ \u{E9}/?");
    assert_eq!(quote::sh(AT, &t), Ok(s("'a'\\''b \"<&>\" $x \\ \u{E9}/?'")));
    assert_eq!(quote::sh(AT, &s("")), Ok(s("''")));
    assert_eq!(quote::rcl(&t), s("\"a'b \\\"<&>\\\" $$x \\\\ \u{E9}/?\""));
    assert_eq!(
        quote::html(&t),
        s("a&#39;b &quot;&lt;&amp;&gt;&quot; $x \\ \u{E9}/?")
    );
    assert_eq!(
        quote::xml(&t),
        s("a&apos;b &quot;&lt;&amp;&gt;&quot; $x \\ \u{E9}/?")
    );
    assert_eq!(
        quote::url(&t),
        s("a%27b%20%22%3C%26%3E%22%20%24x%20%5C%20%C3%A9%2F%3F")
    );
    // "quote.rcl of control characters"
    assert_eq!(
        quote::rcl(&s("\n\r\t\u{1}\u{7F}")),
        s("\"\\n\\r\\t\\u0001\\u007f\"")
    );
}

/// A function that cannot fail, its argument and its result.
type Row = (fn(&Value) -> Value, &'static str, &'static str);

#[test]
fn more_quoting() {
    let rows: [Row; 12] = [
        (quote::rcl, "", "\"\""),
        (
            quote::rcl,
            "\u{0}\u{1F}\u{80}\u{A0}\u{1F600}",
            "\"\\u0000\\u001f\u{80}\u{A0}\u{1F600}\"",
        ),
        (quote::rcl, "$$", "\"$$$$\""),
        (quote::rcl, "'", "\"'\""),
        (quote::html, "", ""),
        (quote::html, "&amp;", "&amp;amp;"),
        (quote::xml, "<a b='c'/>", "&lt;a b=&apos;c&apos;/&gt;"),
        (quote::url, "", ""),
        (quote::url, "AZaz09-._~", "AZaz09-._~"),
        (quote::url, "+=&%", "%2B%3D%26%25"),
        (quote::url, "\u{1F600}", "%F0%9F%98%80"),
        (quote::url, "\u{0}\u{7F}", "%00%7F"),
    ];
    for (f, text, want) in rows {
        assert_eq!(f(&s(text)), s(want), "{text:?}");
    }
    assert_eq!(quote::sh(AT, &s("''")), Ok(s("''\\'''\\'''")));
    assert_eq!(quote::sh(AT, &s("a\nb")), Ok(s("'a\nb'")));
    let e = quote::sh(AT, &s("a\u{0}b")).unwrap_err();
    assert_eq!((e.code, e.pos), (Code::INVALID_ARGUMENT, AT));
}

#[test]
fn versions() {
    // text.yaml, "versions", values.md, section 15.1, and more rows. Each
    // row is a, b, and a < b, a <= b, a == b, a >= b, a > b.
    let rows: [(&str, &str, [bool; 5]); 10] = [
        ("1.9", "1.10", [true, true, false, false, false]),
        ("10.4", "10.4.0", [false, true, true, true, false]),
        ("22.04", "22.4", [false, true, true, true, false]),
        ("2", "1.9.9", [false, false, false, true, true]),
        (
            "100000000000000000000.1",
            "99999999999999999999",
            [false, false, false, true, true],
        ),
        ("1.0.0", "1", [false, true, true, true, false]),
        ("8", "8", [false, true, true, true, false]),
        ("0", "0.0.0", [false, true, true, true, false]),
        ("0.0.1", "0", [false, false, false, true, true]),
        ("007.1", "7.01", [false, true, true, true, false]),
    ];
    for (a, b, want) in rows {
        let (a, b) = (s(a), s(b));
        let got = [
            version::lt(AT, &a, &b),
            version::le(AT, &a, &b),
            version::eq(AT, &a, &b),
            version::ge(AT, &a, &b),
            version::gt(AT, &a, &b),
        ];
        assert_eq!(got, want.map(|w| Ok(Value::bool(w))), "{a:?} {b:?}");
    }
    // "text that is no version"
    for text in [
        "1.0-rc1",
        "",
        ".",
        "1.",
        ".1",
        "1..2",
        "v1",
        " 1",
        "1 ",
        "+1",
        "-1",
        "1,2",
        "\u{FF11}",
        "99.2.invalid",
        "0.0.0.",
    ] {
        for (a, b) in [(s(text), s("1")), (s("1"), s(text))] {
            let e = version::lt(AT, &a, &b).expect_err(text);
            assert_eq!((e.code, e.pos), (Code::INVALID_ARGUMENT, AT), "{text:?}");
        }
    }
}

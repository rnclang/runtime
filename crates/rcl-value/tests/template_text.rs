//! Source examples of sections 10 and 22 of language.md and the expected
//! strings and evaluation order from conformance/evaluate/templates.yaml.

use rcl_value::Value;
use rcl_value::text::{Block, section};

fn list(texts: &[&str]) -> Value {
    Value::list(texts.iter().map(|s| Value::str(s)).collect())
}

#[test]
fn the_lines_of_a_fragment_keep_their_own_breaks() {
    type Example<'a> = (&'a str, &'a [&'a str], Option<&'a str>, &'a str);
    let rows: &[Example<'_>] = &[
        (
            "    ",
            &["server a", "server b"],
            None,
            "    server a\n    server b\n",
        ),
        (
            "  ",
            &["x\n  y\n", "", "\n\nz\n\n"],
            None,
            "  x\n    y\n\n\n\n  z\n\n",
        ),
        ("  ", &["", "\n", " "], None, "\n\n   \n"),
        ("  ", &["α\n", "狗"], Some(""), "  α狗\n"),
        ("  ", &["a", "b", "c"], Some(", "), "  a, b, c\n"),
        ("  ", &["a", "b"], Some("\n\nend: "), "  a\n\n  end: b\n"),
        ("  ", &["", "b"], Some(" / "), "   / b\n"),
        ("", &["$x $(1 + 1) $[y]"], None, "$x $(1 + 1) $[y]\n"),
        ("", &["\n\n"], None, "\n\n"),
    ];
    for &(indent, texts, separator, want) in rows {
        let mut block = Block::default();
        block.push("a:\n");
        block.fragments(
            indent,
            &list(texts),
            separator.map(Value::str).as_ref(),
            true,
        );
        block.push("b\n");
        assert_eq!(
            block.finish().as_str(),
            Some(format!("a:\n{want}b\n").as_str()),
            "{texts:?} with {separator:?}"
        );
    }
}

#[test]
fn absent_and_empty_fragments_have_different_endings() {
    type Ending<'a> = (&'a str, &'a [&'a str], bool, &'a str, &'a str);
    let cases: &[Ending<'_>] = &[
        ("", &[], true, "", ""),
        ("", &[], false, "", ""),
        ("first\n", &[], true, "last\n", "first\nlast\n"),
        ("first\n", &[], true, "", "first\n"),
        ("first\n", &[], false, "", "first"),
        ("first\n", &[""], false, "", "first\n"),
        ("first\n", &[""], true, "", "first\n\n"),
        ("first\n", &["last\n"], false, "", "first\n  last"),
        ("first\n", &["last\n\n"], false, "", "first\n  last\n"),
        ("first\n", &["last"], true, "\n\n", "first\n  last\n\n\n"),
    ];
    for &(prefix, texts, lf, suffix, want) in cases {
        let mut block = Block::default();
        block.push(prefix);
        block.fragments("  ", &list(texts), None, lf);
        block.push(suffix);
        assert_eq!(block.finish().as_str(), Some(want), "{texts:?} lf={lf}");
    }
    let mut block = Block::default();
    block.push("first\n");
    block.fragments("", &list(&[]), None, true);
    block.fragments("", &list(&[]), None, false);
    assert_eq!(block.finish(), Value::str("first"));
}

#[test]
fn a_section_keeps_the_original_index_and_uses_its_separator_only_by_name() {
    let mut order = vec![];
    let hosts = section(
        &mut order,
        ["a", "b", "c"].into_iter().enumerate(),
        |log, (i, name)| {
            log.push(i);
            Ok::<_, ()>(
                (name != "b").then(|| Value::string(format!("Host {i} {name}\n    User deploy\n"))),
            )
        },
        |log| {
            log.push(3);
            Ok(Value::str("\n\n"))
        },
    )
    .unwrap();
    assert_eq!(order, [0, 1, 2, 3]);
    assert_eq!(hosts.texts.as_list().unwrap().len(), 2);
    let mut block = Block::default();
    block.push("# hosts\n");
    block.fragments("", &hosts.texts, Some(&hosts.separator), true);
    block.fragments("", &hosts.texts, None, true);
    assert_eq!(
        block.finish().as_str(),
        Some(
            "# hosts\nHost 0 a\n    User deploy\n\nHost 2 c\n    User deploy\nHost 0 a\n    User deploy\nHost 2 c\n    User deploy\n"
        )
    );
}

#[test]
fn a_section_without_each_has_one_guard_and_zero_or_one_text() {
    for enabled in [true, false] {
        let value = section(
            &mut (),
            [()],
            |_, ()| Ok::<_, ()>(enabled.then(|| Value::str("line"))),
            |_| Ok(Value::str("\n")),
        )
        .unwrap();
        assert_eq!(
            value.texts,
            if enabled { list(&["line"]) } else { list(&[]) }
        );
    }
}

#[test]
fn the_separator_runs_once_after_the_texts_even_for_an_empty_section() {
    for n in [0, 1, 3] {
        let mut calls = 0;
        let result = section(
            &mut calls,
            0..n,
            |_, _| Ok(None),
            |counter| {
                *counter += 1;
                Err("separator")
            },
        );
        assert_eq!(result, Err("separator"));
        assert_eq!(calls, 1);
    }
    let mut order = vec![];
    let result = section(
        &mut order,
        0..3,
        |log, i| {
            log.push(i);
            if i == 1 {
                Err("text")
            } else {
                Ok(Some(Value::str("a")))
            }
        },
        |_| Err("separator"),
    );
    assert_eq!(result, Err("text"));
    assert_eq!(order, [0, 1]);
}

// The streaming implementation must match the four steps of section
// 22.2 even when a separator starts or ends inside an indented line.
#[test]
fn streaming_matches_trim_join_split_and_indent() {
    let parts = ["", "\n", "\n\n", "x", "a\n", "b\n\n", " \n\t", "á\nβ"];
    for a in parts {
        for b in parts {
            let texts = list(&[a, b]);
            for gap in ["", "\n", "\n\n", ", ", "\n- ", "!\n", "\n>\n\n"] {
                let joined = [a, b].map(|s| s.strip_suffix('\n').unwrap_or(s)).join(gap);
                let want = joined
                    .split('\n')
                    .map(|s| {
                        if s.is_empty() {
                            String::new()
                        } else {
                            format!("  {s}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut block = Block::default();
                block.fragments("  ", &texts, Some(&Value::str(gap)), false);
                assert_eq!(
                    block.finish().as_str(),
                    Some(want.as_str()),
                    "{a:?}, {b:?}, separator {gap:?}"
                );
            }
        }
    }
}

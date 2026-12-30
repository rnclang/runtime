//! The rules of operations.md, chapter 4, about files, and those of section
//! 5.2 about the file of `random.string`.

use std::sync::Barrier;

use rcl_rt::Code;
use rcl_rt::clock::{Clock, ManualClock, SystemClock};
use rcl_rt::engine::Operation;
use rcl_rt::host::WriteRequest;
use rcl_rt::op::{DIRECTORY, EXEC, FILE, FS_BYTES, FS_LIST, FS_READ, FS_STAT, LINK, RANDOM_STRING};
use rcl_rt::value::{Value, notation};

use crate::machines::watch;
use crate::on::{Args, On, SECOND, n, s, strs};

/// An operation that has to fail: its name, its arguments and its code.
type Refusal<'a> = (&'a str, &'static dyn Operation, Vec<(&'a str, Value)>, Code);

/// Each operation fails, and the directory of the test is as it was.
#[track_caller]
fn refuse(on: &On, rows: Vec<Refusal<'_>>) {
    let before = on.names(".");
    for (row, op, args, code) in rows {
        on.refuses(&format!("{} {row}", op.info().name), op, &args, code);
        assert_eq!(on.names("."), before, "{row}");
    }
}

fn mode(mode: u32) -> (&'static str, Value) {
    ("mode", n(mode.into()))
}

fn content(text: &str) -> (&'static str, Value) {
    ("content", s(text))
}

fn absent() -> (&'static str, Value) {
    ("state", s("absent"))
}

/// A path, or a directory on the way to it, that the system does not allow
/// the operation on. Root is allowed everything.
pub fn s4_a_path_that_the_system_does_not_allow(on: &On) {
    if on.is_root() {
        return;
    }
    on.sh("mkdir -p locked/dir closed/dir", &[]);
    for name in ["locked/file", "closed/file"] {
        on.put(name, "old", 0o644);
    }
    on.put("secret", "old", 0o000);
    on.sh(
        "ln -s nothing closed/link && chmod 000 locked && chmod 555 closed",
        &[],
    );
    let path = |name: &str| ("path", on.at(name));
    let new = || content("new");
    let to = || ("to", s("elsewhere"));
    let rows: [(&str, &'static dyn Operation, Vec<_>); 24] = [
        (
            "a file that may not be read",
            &FS_READ,
            vec![path("secret")],
        ),
        (
            "a file that may not be read",
            &FS_BYTES,
            vec![path("secret")],
        ),
        (
            "a file that may not be read",
            &FILE,
            vec![path("secret"), new()],
        ),
        ("in a locked directory", &FS_READ, vec![path("locked/file")]),
        (
            "in a locked directory",
            &FS_BYTES,
            vec![path("locked/file")],
        ),
        ("in a locked directory", &FS_STAT, vec![path("locked/file")]),
        ("in a locked directory", &FS_LIST, vec![path("locked/dir")]),
        (
            "in a locked directory",
            &FILE,
            vec![path("locked/file"), new()],
        ),
        (
            "without content in a locked directory",
            &FILE,
            vec![path("locked/file")],
        ),
        (
            "absent in a locked directory",
            &FILE,
            vec![path("locked/file"), absent()],
        ),
        (
            "in a locked directory",
            &DIRECTORY,
            vec![path("locked/dir")],
        ),
        (
            "below a locked directory",
            &DIRECTORY,
            vec![path("locked/new/x")],
        ),
        (
            "absent in a locked directory",
            &DIRECTORY,
            vec![path("locked/dir"), absent()],
        ),
        (
            "in a locked directory",
            &LINK,
            vec![path("locked/link"), to()],
        ),
        (
            "in a locked directory",
            &RANDOM_STRING,
            vec![("length", n(8)), path("locked/file")],
        ),
        ("a locked directory", &FS_LIST, vec![path("locked")]),
        (
            "a new file in a closed directory",
            &FILE,
            vec![path("closed/new"), new()],
        ),
        (
            "a file in a closed directory",
            &FILE,
            vec![path("closed/file"), new()],
        ),
        (
            "absent in a closed directory",
            &FILE,
            vec![path("closed/file"), absent()],
        ),
        (
            "in a closed directory",
            &DIRECTORY,
            vec![path("closed/new")],
        ),
        (
            "absent in a closed directory",
            &DIRECTORY,
            vec![path("closed/dir"), absent()],
        ),
        (
            "a new link in a closed directory",
            &LINK,
            vec![path("closed/new"), to()],
        ),
        (
            "a link in a closed directory",
            &LINK,
            vec![path("closed/link"), to()],
        ),
        (
            "in a closed directory",
            &RANDOM_STRING,
            vec![("length", n(8)), path("closed/new")],
        ),
    ];
    let rows = rows.into_iter();
    refuse(
        on,
        rows.map(|(row, op, args)| (row, op, args, Code::PERMISSION_DENIED))
            .collect(),
    );
    // Even nothing in a locked directory cannot be told from something.
    refuse(
        on,
        vec![(
            "nothing in a locked directory",
            &FS_STAT,
            vec![path("locked/none")],
            Code::PERMISSION_DENIED,
        )],
    );
    on.sh("chmod 755 locked && chmod 644 secret", &[]);
    assert_eq!(on.names("locked"), ["dir", "file"]);
    assert_eq!(on.names("closed"), ["dir", "file", "link"]);
    for name in ["secret", "locked/file", "closed/file"] {
        assert_eq!(on.get(name).text(), "old", "{name}");
    }
}

/// A directory without any permission is no obstacle for root.
pub fn s4_a_path_that_only_root_can_use(on: &On) {
    if !on.is_root() {
        return;
    }
    on.sh("mkdir -p locked/dir && chmod 000 locked", &[]);
    let path = |name: &str| ("path", on.at(name));
    let ran = on.keeps("nothing", &FS_STAT, &[path("locked/none")]);
    assert!(ran.field("output").is_null());
    on.changes(
        "a file",
        &FILE,
        &[path("locked/file"), content("text"), mode(0)],
    );
    on.changes("a link", &LINK, &[path("locked/link"), ("to", s("x"))]);
    on.changes("a directory", &DIRECTORY, &[path("locked/new/x")]);
    let ran = on.keeps("fs.read", &FS_READ, &[path("locked/file")]);
    assert_eq!(ran.field("output"), &s("text"));
    let ran = on.keeps("fs.list", &FS_LIST, &[path("locked")]);
    assert_eq!(ran.field("output").as_list().unwrap().len(), 4);
    for name in ["none", "file", "link"] {
        on.run(&FILE, &[path(&format!("locked/{name}")), absent()]);
    }
    on.changes("absent", &DIRECTORY, &[path("locked/dir"), absent()]);
    assert_eq!(on.names("locked"), ["new"]);
}

/// A slash at the end asks for a directory. Behind a name that nothing has,
/// it is a place in a directory that does not exist.
pub fn s4_a_slash_at_the_end_is_part_of_the_path(on: &On) {
    type Row<'a> = (&'static dyn Operation, Vec<(&'a str, Value)>, Option<Code>);
    on.put("file", "old", 0o600);
    on.sh(
        "mkdir dir && ln -s dir todir && ln -s file tofile && ln -s none dangling && ln -s none/ slash",
        &[],
    );
    let before = on.get("file");
    let missing = Some(Code::FILE_NOT_FOUND);
    let wrong = Some(Code::WRONG_FILE_KIND);
    // The code of every operation that needs a file or a link, that of
    // fs.list, and that of `file` without an entry.
    for (name, code, list, gone) in [
        ("file/", missing, missing, None),
        ("tofile/", missing, missing, None),
        ("none/", missing, missing, None),
        ("dangling/", missing, missing, None),
        ("file/.", missing, missing, None),
        ("dir/", wrong, None, wrong),
        ("todir/", wrong, None, wrong),
    ] {
        let path = ("path", on.at(name));
        // The path goes to the system as it is, and macOS 15 opens the file
        // behind such a link. The machine then does the same.
        if name == "tofile/" && on.sh("cat tofile/ 2>/dev/null; true", &[]) == "old" {
            let ran = on.keeps(name, &FS_READ, &[path]);
            assert_eq!(ran.field("output"), &s("old"));
            continue;
        }
        let rows: [Row<'_>; 8] = [
            (&FS_READ, vec![], code),
            (&FS_BYTES, vec![], code),
            (&FS_LIST, vec![], list),
            (&FILE, vec![content("x")], code),
            (&FILE, vec![mode(0o600)], code),
            (&FILE, vec![absent()], gone),
            (&LINK, vec![("to", s("x"))], code),
            (&RANDOM_STRING, vec![("length", n(8))], code),
        ];
        for (op, mut args, code) in rows {
            args.insert(0, path.clone());
            let row = format!("{name}: {} {:?}", op.info().name, args[1..].first());
            match code {
                Some(code) => on.refuses(&row, op, &args, code),
                None => on.keeps(&row, op, &args),
            };
        }
    }
    let new = [("path", on.at("slash")), content("x")];
    on.refuses("a link to none/", &FILE, &new, Code::FILE_NOT_FOUND);
    assert_eq!(on.get("file"), before);
    let names = ["dangling", "dir", "file", "slash", "todir", "tofile"];
    assert_eq!(on.names("."), names);
}

/// The user and the group of the session by ID and by name. Root also gives
/// a file to other users. A text of digits is an ID even where a user has it
/// as a name, as in the containers of CI.
pub fn s4_an_owner_is_a_name_or_an_id(on: &On) {
    let name = |what: &str| on.sh(&format!("id -{what}n"), &[]).trim_end().to_owned();
    let (uid, gid) = (on.uid.to_string(), on.gid.to_string());
    let mut rows = vec![
        (uid.clone(), gid.clone(), on.uid, on.gid),
        (name("u"), name("g"), on.uid, on.gid),
    ];
    if on.is_root() {
        let ids = on.sh("id -u nobody && id -gn nobody && id -g nobody", &[]);
        let ids: Vec<&str> = ids.lines().collect();
        let nobody = (ids[0].parse().unwrap(), ids[2].parse().unwrap());
        rows.push(("nobody".into(), ids[1].into(), nobody.0, nobody.1));
        rows.push(("12345".into(), "23456".into(), 12345, 23456));
        rows.push(("54321".into(), "54321".into(), 54321, 54321));
    }
    for (i, (owner, group, uid, gid)) in rows.into_iter().enumerate() {
        let who = || [("owner", s(&owner)), ("group", s(&group))];
        let row = format!("{owner}:{group}");
        let check = |name: &str| {
            let found = on.get(name);
            assert_eq!((found.uid, found.gid), (uid, gid), "{name}: {row}");
        };
        let place = |what: &str| format!("{what}{i}");
        let args = |what: &str| [vec![("path", on.at(&place(what)))], who().to_vec()].concat();

        let new = [args("new"), vec![content("text")]].concat();
        on.changes(&row, &FILE, &new);
        check(&place("new"));
        on.changes(&row, &DIRECTORY, &args("dir"));
        check(&place("dir"));
        let random = [args("random"), vec![("length", n(8))]].concat();
        on.changes(&row, &RANDOM_STRING, &random);
        check(&place("random"));
        // An entry of the user of the session changes hands.
        if (uid, gid) != (on.uid, on.gid) {
            on.put(&place("old"), "text", 0o4755);
            on.changes(&row, &FILE, &args("old"));
            check(&place("old"));
            // The change of the owner clears this bit, so the mode is set
            // after it.
            assert_eq!(on.get(&place("old")).mode, 0o4755, "{row}");
            on.sh("mkdir \"$1\" && chmod 2750 \"$1\"", &[&place("olddir")]);
            on.changes(&row, &DIRECTORY, &args("olddir"));
            check(&place("olddir"));
            assert_eq!(on.get(&place("olddir")).mode, 0o2750, "{row}");
        }
    }
}

pub fn s4_an_unknown_owner_changes_nothing(on: &On) {
    on.put("file", "old", 0o640);
    on.sh("mkdir dir", &[]);
    let before = on.get("file");
    for key in ["owner", "group"] {
        let path = |name: &str| ("path", on.at(name));
        // chown would take the colon for the end of the user.
        for name in ["", "0:0"] {
            let args = vec![path("new"), content("x"), (key, s(name))];
            refuse(on, vec![(name, &FILE, args, Code::FILE_ERROR)]);
        }
        let who = || (key, s("no-such-name-of-rcl"));
        let length = ("length", n(8));
        let rows: Vec<Refusal<'_>> = vec![
            (
                "a new file",
                &FILE,
                vec![path("new"), content("x"), who()],
                Code::FILE_ERROR,
            ),
            (
                "another content",
                &FILE,
                vec![path("file"), content("x"), who()],
                Code::FILE_ERROR,
            ),
            (
                "the same content",
                &FILE,
                vec![path("file"), content("old"), who()],
                Code::FILE_ERROR,
            ),
            (
                "no content",
                &FILE,
                vec![path("file"), who()],
                Code::FILE_ERROR,
            ),
            (
                "a new directory",
                &DIRECTORY,
                vec![path("new/x"), who()],
                Code::FILE_ERROR,
            ),
            (
                "a directory",
                &DIRECTORY,
                vec![path("dir"), who()],
                Code::FILE_ERROR,
            ),
            (
                "a value",
                &RANDOM_STRING,
                vec![length, path("new"), who()],
                Code::FILE_ERROR,
            ),
        ];
        refuse(on, rows);
        assert_eq!(on.get("file"), before, "{key}");
    }
}

/// Nothing expands `~`, a variable or a pattern, and every character counts
/// (operations.md, chapter 2).
pub fn s4_a_path_is_taken_as_it_is(on: &On) {
    on.put("other", "other", 0o644);
    // 255 bytes, the most that a name can have, in characters of three.
    let long = "\u{20ac}".repeat(85);
    let names = [
        "~",
        "$HOME",
        "`id`",
        "*",
        "?[a]",
        "-n",
        "a  b",
        "it's",
        "\"",
        "back\\slash",
        "\\n",
        "two\nlines",
        "line feed\n",
        "\ttab ",
        ".hidden",
        "..double",
        "é",
        &long,
    ];
    for name in names {
        let path = ("path", on.at(name));
        let write = [path.clone(), content("text")];
        on.changes(name, &FILE, &write);
        let read = on.keeps(name, &FS_READ, std::slice::from_ref(&path));
        assert_eq!(read.field("output"), &s("text"), "{name:?}");
        let info = on.keeps(name, &FS_STAT, std::slice::from_ref(&path));
        let info = info.field("output").as_record().unwrap();
        assert_eq!(info.field("name"), Some(&s(name)));
    }
    let listed = on.keeps("fs.list", &FS_LIST, &[("path", s(&on.dir))]);
    let mut want: Vec<&str> = names.into_iter().chain(["other"]).collect();
    want.sort_unstable();
    let entries = listed.field("output").as_list().unwrap();
    let field = |e: &Value, name: &str| e.as_record().unwrap().field(name).unwrap().clone();
    let got: Vec<Value> = entries.iter().map(|e| field(e, "name")).collect();
    assert_eq!(got, want.iter().map(|name| s(name)).collect::<Vec<_>>());
    let paths: Vec<Value> = entries.iter().map(|e| field(e, "path")).collect();
    assert_eq!(
        paths,
        want.iter().map(|name| on.at(name)).collect::<Vec<_>>()
    );

    for name in names {
        let path = ("path", on.at(name));
        on.changes(name, &FILE, &[path.clone(), absent()]);
        on.changes(name, &LINK, &[path.clone(), ("to", s(name))]);
        on.changes(name, &LINK, &[path.clone(), ("to", s("elsewhere"))]);
        on.changes(name, &FILE, &[path.clone(), absent()]);
        on.changes(name, &DIRECTORY, std::slice::from_ref(&path));
        on.changes(name, &DIRECTORY, &[path, absent()]);
    }
    assert_eq!(on.names("."), ["other"]);
    assert_eq!(on.get("other").text(), "other");
}

pub fn s4_1_fs_read_gives_the_text_of_a_regular_file(on: &On) {
    let text = "\u{feff}h\u{e9}llo\r\n\0\n";
    on.put("file", text, 0o644);
    on.put("bytes", b"\xff", 0o644);
    on.put("empty", "", 0o644);
    on.sh(
        "mkdir dir && mkfifo pipe && ln -s file link && ln -s link chain && ln -s none dangling \
         && ln -s loop loop && ln -s dir todir",
        &[],
    );
    for (name, want) in [
        ("file", text),
        ("link", text),
        ("chain", text),
        ("empty", ""),
    ] {
        let ran = on.keeps(name, &FS_READ, &[("path", on.at(name))]);
        assert_eq!(ran.field("output"), &s(want), "{name}");
    }
    let path = |name: &str| vec![("path", on.at(name))];
    for op in [&FS_READ as &'static dyn Operation, &FS_BYTES] {
        refuse(
            on,
            vec![
                ("nothing", op, path("none"), Code::FILE_NOT_FOUND),
                (
                    "a link to nothing",
                    op,
                    path("dangling"),
                    Code::FILE_NOT_FOUND,
                ),
                (
                    "a path through a file",
                    op,
                    path("file/x"),
                    Code::FILE_NOT_FOUND,
                ),
                ("a link to itself", op, path("loop"), Code::FILE_ERROR),
                ("a directory", op, path("dir"), Code::WRONG_FILE_KIND),
                (
                    "a link to a directory",
                    op,
                    path("todir"),
                    Code::WRONG_FILE_KIND,
                ),
                ("a named pipe", op, path("pipe"), Code::WRONG_FILE_KIND),
                (
                    "a device",
                    op,
                    vec![("path", s("/dev/null"))],
                    Code::WRONG_FILE_KIND,
                ),
            ],
        );
    }
    refuse(
        on,
        vec![(
            "a content that is not text",
            &FS_READ,
            path("bytes"),
            Code::NOT_TEXT,
        )],
    );
}

/// The link stays, and the file behind it is the target.
pub fn s4_2_1_a_link_is_followed_and_stays(on: &On) {
    on.put("file", "old", 0o640);
    let absolute = on.path("file");
    on.sh(
        "mkdir sub && ln -s ../file sub/relative && ln -s sub/relative chain && ln -s \"$1\" absolute \
         && ln -s new dangling && ln -s none/file lost && ln -s loop loop",
        &[&absolute],
    );
    for (i, name) in ["sub/relative", "chain", "absolute"]
        .into_iter()
        .enumerate()
    {
        let to = on.target(name);
        let text = i.to_string();
        on.changes(name, &FILE, &[("path", on.at(name)), content(&text)]);
        let found = on.get("file");
        assert_eq!((found.text(), found.mode), (text.as_str(), 0o640), "{name}");
        assert_eq!(on.target(name), to, "{name}");
        on.changes(
            name,
            &FILE,
            &[("path", on.at(name)), mode(0o640 + i as u32 + 1)],
        );
        assert_eq!(on.get("file").mode, 0o640 + i as u32 + 1, "{name}");
        on.sh("chmod 640 file", &[]);
    }
    on.changes(
        "a link to nothing",
        &FILE,
        &[("path", on.at("dangling")), content("made")],
    );
    assert_eq!(on.get("new").text(), "made");
    assert_eq!(on.target("dangling"), "new");
    let path = |name: &str| vec![("path", on.at(name)), content("x")];
    refuse(
        on,
        vec![
            (
                "a link into a missing directory",
                &FILE,
                path("lost"),
                Code::FILE_NOT_FOUND,
            ),
            ("a link to itself", &FILE, path("loop"), Code::FILE_ERROR),
        ],
    );
}

pub fn s4_2_2_a_target_that_cannot_be_written(on: &On) {
    on.put("file", "old", 0o644);
    on.sh("mkdir dir && mkfifo pipe && ln -s dir todir", &[]);
    let path = |name: &str| vec![("path", on.at(name)), content("x")];
    refuse(
        on,
        vec![
            (
                "in a missing directory",
                &FILE,
                path("none/file"),
                Code::FILE_NOT_FOUND,
            ),
            ("in a file", &FILE, path("file/x"), Code::FILE_NOT_FOUND),
            ("a directory", &FILE, path("dir"), Code::WRONG_FILE_KIND),
            (
                "a link to a directory",
                &FILE,
                path("todir"),
                Code::WRONG_FILE_KIND,
            ),
            ("a named pipe", &FILE, path("pipe"), Code::WRONG_FILE_KIND),
            (
                "a device",
                &FILE,
                vec![("path", s("/dev/null")), content("x")],
                Code::WRONG_FILE_KIND,
            ),
        ],
    );
    assert_eq!(on.get("file").text(), "old");
}

pub fn s4_2_4_the_content_is_written_as_it_is(on: &On) {
    let long = "0123456789".repeat(30_000);
    let mut other = long.clone();
    other.replace_range(299_999.., "x");
    let rows = [
        ("a text", s("one\n")),
        ("another one of the same size", s("two\n")),
        ("no line feed", s("two")),
        (
            "line ends, marks and U+0000",
            s("\u{feff}a\r\nrclmark-0 go\n\0b\n\n"),
        ),
        ("nothing", s("")),
        ("bytes", Value::bytes((0..=255).collect())),
        ("a long text", s(&long)),
        ("one that differs in the last byte", s(&other)),
        ("a shorter one", s(&long[..1000])),
    ];
    for (row, value) in rows {
        on.changes(
            row,
            &FILE,
            &[("path", on.at("file")), ("content", value.clone())],
        );
        let want = value
            .as_bytes()
            .or(value.as_str().map(str::as_bytes))
            .unwrap();
        assert!(on.get("file").content == want, "{row}");
    }
    assert_eq!(on.names("."), ["file"]);
}

/// The mode does not depend on the mask of the session, which takes the
/// write permission of the group and of others in every container of CI.
pub fn s4_2_5_a_new_file_gets_its_group_and_mode(on: &On) {
    for (row, more, want) in [
        ("0o644 without a mode", None, 0o644),
        ("a mode that the mask would change", Some(0o666), 0o666),
        ("a private mode", Some(0o400), 0o400),
        ("no permission", Some(0), 0),
        ("the set-user-ID bit", Some(0o4711), 0o4711),
    ] {
        let mut args = vec![("path", on.at("file")), content("text")];
        args.extend(more.map(mode));
        if want == 0 && !on.is_root() {
            // The second time may not read what it made.
            let ran = on.run(&FILE, &args);
            assert_eq!(ran.show(&["changed"]), "changed=true", "{}", ran.message());
        } else {
            on.changes(row, &FILE, &args);
        }
        assert_eq!(
            on.sh("ls -l file | cut -c 1-10", &[]).trim_end(),
            symbols(want),
            "{row}"
        );
        on.sh("rm -f file", &[]);
    }
    // Without a mode, a content that is not public gives a private file.
    let clock = SystemClock::new();
    let secret = WriteRequest {
        path: on.path("secret"),
        content: Some(b"text".to_vec()),
        sensitive: true,
        ..WriteRequest::default()
    };
    let written = on.machine.write(&secret, &watch(&clock, 60)).unwrap();
    assert!(written.changed);
    assert_eq!(on.get("secret").mode, 0o600);
    // The group that the system gives a new file in the directory. Only
    // root can give the directory another group than that of the session.
    if on.is_root() {
        on.sh(
            "mkdir shared && chown 0:23456 shared && chmod 2775 shared",
            &[],
        );
        let path = ("path", on.at("shared/file"));
        on.changes(
            "the group of the directory",
            &FILE,
            &[path, content("text")],
        );
        assert_eq!(on.get("shared/file").gid, 23456);
    }
}

/// The first ten characters of `ls -l` for a regular file.
fn symbols(mode: u32) -> String {
    let mut text = String::from("-");
    for (shift, special) in [(6, 0o4000), (3, 0o2000), (0, 0o1000)] {
        let bits = mode >> shift;
        text.push(if bits & 4 != 0 { 'r' } else { '-' });
        text.push(if bits & 2 != 0 { 'w' } else { '-' });
        text.push(match (bits & 1 != 0, mode & special != 0) {
            (true, true) => 's',
            (true, false) => 'x',
            (false, true) => 'S',
            (false, false) => '-',
        });
    }
    text
}

pub fn s4_2_5_a_replaced_file_keeps_its_owner_and_mode(on: &On) {
    on.put("file", "old", 0o600);
    if on.is_root() {
        on.sh("chown 12345:23456 file", &[]);
    }
    on.sh("chmod 6751 file", &[]);
    let before = on.get("file");
    on.changes(
        "another content",
        &FILE,
        &[("path", on.at("file")), content("new")],
    );
    let after = on.get("file");
    assert_eq!(after.text(), "new");
    assert_eq!(
        (after.uid, after.gid, after.mode),
        (before.uid, before.gid, 0o6751)
    );
    let args = [("path", on.at("file")), content("newer"), mode(0o604)];
    on.changes("another content and mode", &FILE, &args);
    let after = on.get("file");
    assert_eq!(
        (after.uid, after.gid, after.mode),
        (before.uid, before.gid, 0o604)
    );
}

/// If the machine cannot give the new file the owner of the old one, the
/// old one stays. It needs a file of another user in a directory of the
/// session.
pub fn s4_2_5_an_owner_that_cannot_be_kept(on: &On) {
    if on.is_root() {
        return;
    }
    let of_root = |owner: &'static str| ("owner", s(owner));
    on.put("own", "old", 0o644);
    let own = |who| vec![("path", on.at("own")), content("new"), of_root(who)];
    refuse(
        on,
        vec![
            (
                "an owner that cannot be given",
                &FILE,
                own("0"),
                Code::PERMISSION_DENIED,
            ),
            (
                "the same by its name",
                &FILE,
                own("root"),
                Code::PERMISSION_DENIED,
            ),
        ],
    );
    if on
        .sh_as_root("echo old >file && chown 0:0 file && chmod 664 file", &[])
        .is_none()
    {
        eprintln!("skipped a part: the test cannot be root on this machine");
        return;
    }
    let before = on.get("file");
    let args = |more: Vec<(&'static str, Value)>| [vec![("path", on.at("file"))], more].concat();
    refuse(
        on,
        vec![
            (
                "another content",
                &FILE,
                args(vec![content("new")]),
                Code::PERMISSION_DENIED,
            ),
            (
                "another mode",
                &FILE,
                args(vec![mode(0o600)]),
                Code::PERMISSION_DENIED,
            ),
        ],
    );
    assert_eq!(on.get("file"), before);
    on.keeps("the same content", &FILE, &args(vec![content("old\n")]));
}

/// How a test gives a file an ACL on this machine, and shows its entries for
/// other users.
struct Acls {
    give: &'static str,
    give_default: &'static str,
    show: &'static str,
}

impl Acls {
    /// `None` on a machine without the programs or on a file system without
    /// ACLs. Where `RCL_TEST_ACL` is not empty, both must be there.
    fn new(on: &On) -> Option<Acls> {
        let kind = on.sh(
            "if [ \"$(uname)\" = Darwin ]; then echo macos
             elif : >probe && setfacl -m u:1:r probe 2>/dev/null; then echo posix
             else echo none; fi; rm -f probe",
            &[],
        );
        match kind.trim_end() {
            "macos" => Some(Acls {
                give: "chmod +a 'daemon allow read' \"$1\"",
                give_default: "chmod +a 'daemon allow read,file_inherit' \"$1\"",
                show: "ls -le \"$1\" | sed -n 's/^ [0-9]*: //p'",
            }),
            "posix" => Some(Acls {
                give: "setfacl -m u:1:r \"$1\"",
                give_default: "setfacl -d -m u:1:r \"$1\"",
                show: "getfacl -cpEn \"$1\" | sed -n '/^user:[0-9]/p'",
            }),
            _ => {
                let required = std::env::var("RCL_TEST_ACL").unwrap_or_default();
                assert!(required.is_empty(), "the machine has no ACLs");
                eprintln!("skipped: the machine has no ACLs");
                None
            }
        }
    }

    fn of(&self, on: &On, name: &str) -> String {
        on.sh(self.show, &[name]).trim_end().to_owned()
    }
}

/// The new file and the copy have the entries of the old file. Its mode is
/// the one of the arguments, or that of the old file: without the entries,
/// the bits of the group would give the group a right that it did not have.
pub fn s4_2_a_replaced_file_keeps_its_acl(on: &On) {
    let Some(acls) = Acls::new(on) else { return };
    for (row, given, want) in [
        ("the mode stays", None, 0o640),
        ("another mode", Some(0o600), 0o600),
    ] {
        on.put("file", "old", 0o600);
        on.sh(acls.give, &["file"]);
        on.sh("rm -f copy; chmod 640 file", &[]);
        let entries = acls.of(on, "file");
        assert_ne!(entries, "", "{row}: the test gives an ACL");
        let mut args = vec![
            ("path", on.at("file")),
            content("new"),
            ("backup", on.at("copy")),
        ];
        args.extend(given.map(mode));
        on.changes(row, &FILE, &args);
        for (name, text, bits) in [("file", "new", want), ("copy", "old", 0o640)] {
            let found = on.get(name);
            assert_eq!((found.text(), found.mode), (text, bits), "{row}: {name}");
            assert_eq!(acls.of(on, name), entries, "{row}: {name}");
        }
    }
    // The copy of a file behind a link is for the user of the session.
    on.sh("rm -f copy; ln -s file link", &[]);
    let args = [
        ("path", on.at("link")),
        content("newer"),
        ("backup", on.at("copy")),
    ];
    on.changes("through a link", &FILE, &args);
    assert_ne!(acls.of(on, "file"), "", "through a link");
    assert_eq!(acls.of(on, "copy"), "", "through a link");
    assert_eq!(on.get("copy").mode, 0o600, "through a link");
}

/// A directory gives its default ACL only to a file that replaces nothing.
pub fn s4_2_a_new_file_gets_the_acl_of_its_directory(on: &On) {
    let Some(acls) = Acls::new(on) else { return };
    on.sh(
        "mkdir shared && echo old >shared/old && chmod 640 shared/old",
        &[],
    );
    on.sh(acls.give_default, &["shared"]);
    for (name, inherits) in [("shared/old", false), ("shared/new", true)] {
        let args = [("path", on.at(name)), content("text"), mode(0o640)];
        on.changes(name, &FILE, &args);
        assert_eq!(!acls.of(on, name).is_empty(), inherits, "{name}");
        assert_eq!(on.get(name).mode, 0o640, "{name}");
    }
}

/// Behind a shell, the `cp` of the machine has to know how to copy them.
pub fn s4_2_a_replaced_file_keeps_its_attributes(on: &On) {
    let kind = on.sh(
        "echo old >file
         if [ \"$(uname)\" = Darwin ]; then xattr -w user.origin test file && echo macos
         elif setfattr -n user.origin -v test file 2>/dev/null; then echo linux
         else echo none; fi",
        &[],
    );
    let show = match kind.trim_end() {
        "macos" => "xattr -p user.origin \"$1\" 2>/dev/null || :",
        "linux" => "getfattr --only-values -n user.origin \"$1\" 2>/dev/null || :",
        _ => {
            let required = std::env::var("RCL_TEST_ACL").unwrap_or_default();
            assert!(required.is_empty(), "the machine has no attributes");
            eprintln!("skipped: the machine has no extended attributes");
            return;
        }
    };
    let copies = on.sh(
        ": >to; cp --attributes-only --preserve=xattr file to 2>/dev/null && echo yes || echo no",
        &[],
    );
    let args = [
        ("path", on.at("file")),
        content("new"),
        ("backup", on.at("copy")),
    ];
    on.changes("another content", &FILE, &args);
    let want = if on.local || copies.trim_end() == "yes" {
        "test"
    } else {
        ""
    };
    for (name, text) in [("file", "new"), ("copy", "old\n")] {
        assert_eq!(on.get(name).text(), text, "{name}");
        assert_eq!(on.sh(show, &[name]).trim_end(), want, "{name}");
    }
}

pub fn s4_2_6_a_file_that_does_not_differ_stays(on: &On) {
    on.put("file", "text", 0o640);
    let before = on.get("file");
    let (uid, gid) = (s(&on.uid.to_string()), s(&before.gid.to_string()));
    let path = ("path", on.at("file"));
    for (row, args) in [
        ("the content", vec![content("text")]),
        (
            "the content and the mode",
            vec![content("text"), mode(0o640)],
        ),
        (
            "everything",
            vec![content("text"), mode(0o640), ("owner", uid), ("group", gid)],
        ),
        ("the mode without content", vec![mode(0o640)]),
        ("no content and nothing to set", vec![]),
        // They are for a new file, and there is none.
        (
            "the content with validate",
            vec![content("text"), ("validate", strs(&["false"]))],
        ),
        (
            "the content with backup",
            vec![content("text"), ("backup", on.at("file.bak"))],
        ),
    ] {
        on.keeps(row, &FILE, &[vec![path.clone()], args].concat());
        assert_eq!(on.get("file"), before, "{row}");
        assert_eq!(on.names("."), ["file"], "{row}");
    }
}

pub fn s4_2_7_only_the_owner_and_the_mode_are_set_in_place(on: &On) {
    on.put("file", "text", 0o640);
    let before = on.get("file");
    let path = ("path", on.at("file"));
    for (row, args, bits) in [
        (
            "with the content",
            vec![content("text"), mode(0o600)],
            0o600,
        ),
        ("without it", vec![mode(0o4755)], 0o4755),
        ("fewer bits", vec![mode(0o644)], 0o644),
    ] {
        on.changes(row, &FILE, &[vec![path.clone()], args].concat());
        let found = on.get("file");
        assert_eq!((found.inode, found.mode), (before.inode, bits), "{row}");
        assert_eq!(found.text(), "text", "{row}");
    }
}

/// A reader of the old file sees the old content, and so does a hard link.
pub fn s4_2_8_a_new_file_takes_the_place_of_the_target(on: &On) {
    on.put("file", "old", 0o644);
    on.sh("ln file hard", &[]);
    let before = on.get("file");
    on.changes(
        "another content",
        &FILE,
        &[("path", on.at("file")), content("new")],
    );
    let after = on.get("file");
    assert_eq!(after.text(), "new");
    assert_ne!(after.inode, before.inode);
    let hard = on.get("hard");
    assert_eq!((hard.inode, hard.text()), (before.inode, "old"));
    assert_eq!(on.names("."), ["file", "hard"]);
}

pub fn s4_2_without_content_the_file_must_exist(on: &On) {
    on.sh("mkdir dir && mkfifo pipe && ln -s none dangling", &[]);
    let path = |name: &str| vec![("path", on.at(name)), mode(0o600)];
    refuse(
        on,
        vec![
            ("nothing", &FILE, path("none"), Code::FILE_NOT_FOUND),
            (
                "a link to nothing",
                &FILE,
                path("dangling"),
                Code::FILE_NOT_FOUND,
            ),
            (
                "in a missing directory",
                &FILE,
                path("none/file"),
                Code::FILE_NOT_FOUND,
            ),
            ("a directory", &FILE, path("dir"), Code::WRONG_FILE_KIND),
            ("a named pipe", &FILE, path("pipe"), Code::WRONG_FILE_KIND),
        ],
    );
}

pub fn s4_2_an_absent_file(on: &On) {
    on.put("file", "text", 0o000);
    on.put("target", "text", 0o644);
    on.sh(
        "mkdir dir && mkfifo pipe && ln -s target link && ln -s none dangling && ln -s dir todir",
        &[],
    );
    let args = |name: &str| vec![("path", on.at(name)), absent()];
    for name in ["file", "link", "dangling", "todir"] {
        on.changes(name, &FILE, &args(name));
        assert_eq!(on.found(name), None, "{name}");
    }
    assert_eq!(
        on.get("target").text(),
        "text",
        "the file behind a link stays"
    );
    for name in ["none", "none/file", "target/x"] {
        on.keeps(name, &FILE, &args(name));
    }
    refuse(
        on,
        vec![
            ("a directory", &FILE, args("dir"), Code::WRONG_FILE_KIND),
            ("a named pipe", &FILE, args("pipe"), Code::WRONG_FILE_KIND),
        ],
    );
}

/// The command gets the path of the new file after its own arguments, when
/// the file has its content and its mode.
pub fn s4_2_validate_checks_the_new_file(on: &On) {
    on.put("file", "old", 0o640);
    let file =
        |text: &str, cmd: Value| vec![("path", on.at("file")), content(text), ("validate", cmd)];
    let script = |text: &str| strs(&["sh", "-c", text, "name"]);
    let check = "[ $# = 1 ] && [ \"${1%/*}\" = \"$(cd \"${1%/*}\" && pwd)\" ] && grep -q new \"$1\" \
                 && ls -l \"$1\" | grep -q '^-rw-r-----' && [ -z \"$(cat)\" ]";
    on.changes("a command that accepts", &FILE, &file("new", script(check)));
    assert_eq!(on.get("file").text(), "new");

    let before = on.get("file");
    let refused = "echo out; echo \"line 7: $(cat \"$1\")\" >&2; exit 3";
    for (row, cmd, parts) in [
        (
            "a command that refuses",
            script(refused),
            vec![
                "sh refused the new file: it ended with the exit code 3",
                "line 7: bad",
            ],
        ),
        // The shell of a machine gives a number for a signal, which a
        // program can also exit with. The message calls it no exit code.
        (
            "a command that a signal ends",
            script("kill -KILL $$"),
            vec!["sh refused the new file: it "],
        ),
        (
            "a command that ends with 127",
            script("exit 127"),
            vec!["sh refused the new file: it ended with the exit code 127"],
        ),
        (
            "a program that does not exist",
            strs(&["rcl-no-such-program"]),
            vec!["rcl-no-such-program"],
        ),
        (
            "a path to nothing",
            strs(&["/no/such/program"]),
            vec!["/no/such/program"],
        ),
    ] {
        let signal = row == "a command that a signal ends";
        let ran = on.refuses(row, &FILE, &file("bad", cmd), Code::VALIDATION_FAILED);
        for part in parts {
            assert!(ran.message().contains(part), "{row}: {}", ran.message());
        }
        assert!(
            !signal || !ran.message().contains("exit code"),
            "{row}: {}",
            ran.message()
        );
        assert_eq!(on.get("file"), before, "{row}");
        assert_eq!(on.names("."), ["file"], "{row}");
    }
}

/// A deadline and a cancellation have the outcome unknown (chapter 7), also
/// if the machine knows that the target did not change.
pub fn s4_2_validate_that_is_ended_leaves_the_target(on: &On) {
    on.put("file", "old", 0o644);
    let before = on.get("file");
    for (started, code) in [("one", Code::TIMEOUT), ("two", Code::CANCELED)] {
        let script = "touch \"$0\"; sleep 20";
        let args = [
            ("path", on.at("file")),
            content("new"),
            ("validate", strs(&["sh", "-c", script, &on.path(started)])),
        ];
        let ran = if code == Code::TIMEOUT {
            let clock = ManualClock::new(SystemClock::new().now());
            let pass = || clock.advance(SECOND);
            on.run_and_stop(started, &clock, Some(SECOND), &pass, &FILE, &args)
        } else {
            let clock = SystemClock::new();
            let canceler = clock.canceler();
            let cancel = || canceler.request();
            on.run_and_stop(started, &clock, None, &cancel, &FILE, &args)
        };
        assert_eq!(
            format!(
                "{} {}",
                ran.show(&["status", "outcome", "changed"]),
                ran.code()
            ),
            format!("status=\"failed\" outcome=\"unknown\" changed=null {code}"),
            "{}",
            ran.message()
        );
        let canceled = ran.message().contains("the run was canceled");
        assert_eq!(canceled, code == Code::CANCELED, "{}", ran.message());
        assert_eq!(on.get("file"), before, "{code}");
    }
}

/// `validate` finds its program as `exec` does, so a command that only a
/// shell has is no program, and neither is a script without a line `#!`.
pub fn s4_2_validate_runs_a_program_of_the_machine(on: &On) {
    on.put("file", "old", 0o644);
    on.put("bare", "exit 0\n", 0o755);
    for cmd in [
        &["exit", "0"][..],
        &[&on.path("bare")],
        &["return", "0"],
        &["rcl_warn", "x"],
        &["eval", ":"],
    ] {
        let args = [
            ("path", on.at("file")),
            content("new"),
            ("validate", strs(cmd)),
        ];
        on.refuses(&cmd.join(" "), &FILE, &args, Code::VALIDATION_FAILED);
        assert_eq!(on.get("file").text(), "old", "{cmd:?}");
    }
    // A file that starts like a binary, but the system refuses it. The
    // shell of another machine may try it (sessions.md, section 5.1).
    if on.local {
        on.put("binary", b"\x7fELF\nexit 0\n", 0o755);
        let args = [
            ("path", on.at("file")),
            content("new"),
            ("validate", strs(&[&on.path("binary")])),
        ];
        on.refuses("a binary", &FILE, &args, Code::VALIDATION_FAILED);
        assert_eq!(on.get("file").text(), "old");
    }
    let args = [
        ("path", on.at("file")),
        content("new"),
        ("validate", strs(&["test", "-s"])),
    ];
    on.changes("a program that is also built into the shell", &FILE, &args);
}

pub fn s4_2_backup_keeps_the_content_before_the_change(on: &On) {
    on.put("file", "v1", 0o4750);
    let args = |name: &str, text: &str, backup: &str| {
        vec![
            ("path", on.at(name)),
            content(text),
            ("backup", on.at(backup)),
        ]
    };
    on.changes("a new copy", &FILE, &args("file", "v2", "file.bak"));
    let copy = on.get("file.bak");
    assert_eq!((copy.text(), copy.mode), ("v1", 0o750));
    on.changes("the next copy", &FILE, &args("file", "v3", "file.bak"));
    assert_eq!(on.get("file.bak").text(), "v2");
    assert_eq!(on.get("file").text(), "v3");
    // The names are too long for the names of the two new files to hold them.
    let (long, copy) = ("a".repeat(255), "b".repeat(255));
    on.put(&long, "v1", 0o644);
    on.changes("long names", &FILE, &args(&long, "v2", &copy));
    assert_eq!(on.get(&copy).text(), "v1");
    assert_eq!(on.get(&long).text(), "v2");

    on.changes(
        "a new file has no copy",
        &FILE,
        &args("new", "text", "new.bak"),
    );
    assert_eq!(on.found("new.bak"), None);
    on.sh("ln -s file link && ln -s made dangling", &[]);
    on.changes("through a link", &FILE, &args("link", "v4", "link.bak"));
    let copy = on.get("link.bak");
    assert_eq!((copy.text(), copy.mode), ("v3", 0o600), "through a link");
    on.changes(
        "a link to nothing has no copy",
        &FILE,
        &args("dangling", "text", "made.bak"),
    );
    assert_eq!(on.found("made.bak"), None);
}

/// The copy has the owner and the group of the old file, and its mode without
/// a bit above `0o777`. It takes nothing from a copy that is there already.
pub fn s4_2_backup_is_as_private_as_the_old_file(on: &On) {
    let owners = if on.is_root() {
        vec!["0:0", "12345:23456"]
    } else {
        vec![""]
    };
    for owner in owners {
        for there in [false, true] {
            let row = format!("{owner}: {there}");
            on.sh("rm -f file copy", &[]);
            on.put("file", "old", 0o600);
            if there {
                on.put("copy", "older", 0o666);
            }
            on.sh(
                "[ -z \"$1\" ] || chown \"$1\" file; chmod 6750 file",
                &[owner],
            );
            let old = on.get("file");
            let args = [
                ("path", on.at("file")),
                content("new"),
                ("backup", on.at("copy")),
            ];
            on.changes(&row, &FILE, &args);
            let copy = on.get("copy");
            assert_eq!(
                (copy.text(), copy.uid, copy.gid, copy.mode),
                ("old", old.uid, old.gid, 0o750),
                "{row}"
            );
            let new = on.get("file");
            assert_eq!(
                (new.text(), new.uid, new.gid, new.mode),
                ("new", old.uid, old.gid, 0o6750),
                "{row}"
            );
        }
    }
}

pub fn s4_2_backup_that_cannot_be_written(on: &On) {
    on.put("file", "old", 0o644);
    on.sh(
        "mkdir dir && mkfifo pipe && ln -s none tolink && ln -s file link && ln file hard",
        &[],
    );
    let before = on.get("file");
    let args = |name: &str, backup: &str| {
        vec![
            ("path", on.at(name)),
            content("new"),
            ("backup", on.at(backup)),
        ]
    };
    refuse(
        on,
        vec![
            (
                "a copy over a link",
                &FILE,
                args("file", "tolink"),
                Code::WRONG_FILE_KIND,
            ),
            (
                "a copy over a directory",
                &FILE,
                args("file", "dir"),
                Code::WRONG_FILE_KIND,
            ),
            (
                "a copy over a named pipe",
                &FILE,
                args("file", "pipe"),
                Code::WRONG_FILE_KIND,
            ),
            (
                "a copy in a missing directory",
                &FILE,
                args("file", "no/copy"),
                Code::FILE_NOT_FOUND,
            ),
            // The copy would take the place of what it copies.
            (
                "the file behind the link",
                &FILE,
                args("link", "file"),
                Code::INVALID_ARGUMENT,
            ),
            (
                "another spelling of the path",
                &FILE,
                args("file", "./file"),
                Code::INVALID_ARGUMENT,
            ),
            (
                "another name of the file",
                &FILE,
                args("file", "hard"),
                Code::INVALID_ARGUMENT,
            ),
        ],
    );
    assert_eq!(on.get("file"), before);
}

pub fn s4_3_fs_stat_describes_an_entry(on: &On) {
    on.put("file", "text", 0o4640);
    on.sh(
        "mkdir dir && chmod 1770 dir && mkfifo pipe && chmod 600 pipe && ln -s dir link \
         && TZ=UTC touch -t 200102030405.06 file dir pipe",
        &[],
    );
    let time = r#"{"$datetime":"2001-02-03T04:05:06Z"}"#;
    let fields = |name: &str, kind: &str, size: u32, bits: u32, path: &str| {
        format!(
            r#"{{"name":"{name}","path":"{path}","kind":"{kind}","size":{size},"modified":{time},"permissions":{bits}}}"#
        )
    };
    for (name, path, kind, size, bits) in [
        ("file", "file", "file", 4, 0o4640),
        ("dir", "dir", "directory", 0, 0o1770),
        ("dir", "dir/", "directory", 0, 0o1770),
        ("dir", "./dir//", "directory", 0, 0o1770),
        ("pipe", "pipe", "other", 0, 0o600),
    ] {
        let ran = on.keeps(path, &FS_STAT, &[("path", on.at(path))]);
        let want = fields(name, kind, size, bits, &on.path(path));
        assert_eq!(notation::write(ran.field("output")), want, "{path}");
    }
    // A link has the mode and the time that the system gives it. A slash at
    // the end does not follow it.
    for path in ["link", "link/"] {
        let ran = on.keeps(path, &FS_STAT, &[("path", on.at(path))]);
        let info = ran.field("output").as_record().unwrap();
        let field = |name| info.field(name).unwrap().clone();
        assert_eq!((field("name"), field("path")), (s("link"), on.at(path)));
        assert_eq!((field("kind"), field("size")), (s("link"), n(0)), "{path}");
    }
    let root = on.keeps("/", &FS_STAT, &[("path", s("/"))]);
    let root = root
        .field("output")
        .as_record()
        .unwrap()
        .field("kind")
        .cloned();
    assert_eq!(root, Some(s("directory")));
    for path in ["none", "none/x", "file/x", "link/none"] {
        let ran = on.keeps(path, &FS_STAT, &[("path", on.at(path))]);
        assert!(ran.field("output").is_null(), "{path}");
    }
}

pub fn s4_4_fs_list_gives_the_entries_in_order(on: &On) {
    on.sh(
        "mkdir dir dir/sub empty && ln -s a dir/link && ln -s none dir/dangling && mkfifo dir/pipe \
         && ln -s dir todir && ln -s none dangling && ln -s loop loop && mkfifo pipe && touch file \
         dir/sub/deep",
        &[],
    );
    // Not "B" next to "b": the file system of macOS ignores the case.
    for name in ["b", "a", "C", ".hidden", "..double", "\u{e9}", "z", "-n"] {
        on.put(&format!("dir/{name}"), "text", 0o600);
    }
    let kinds = |path: &str, args: Args<'_>| -> String {
        let args = [&[("path", on.at(path))], args].concat();
        let ran = on.keeps(path, &FS_LIST, &args);
        let entries = ran.field("output").as_list().unwrap().iter();
        let entries: Vec<String> = entries
            .map(|e| {
                let info = e.as_record().unwrap();
                let field = |name: &str| info.field(name).unwrap().as_str().unwrap().to_owned();
                let (name, from) = (field("name"), field("path"));
                let dir = on.path(path);
                assert_eq!(from, format!("{}/{name}", dir.trim_end_matches('/')));
                let size = info.field("size").unwrap().as_int().unwrap();
                format!("{name}:{}:{size}", &field("kind")[..1])
            })
            .collect();
        entries.join(" ")
    };
    let all = "-n:f:4 ..double:f:4 .hidden:f:4 C:f:4 a:f:4 b:f:4 dangling:l:0 link:l:0 pipe:o:0 \
               sub:d:0 z:f:4 \u{e9}:f:4";
    for path in ["dir", "dir/", "todir", "todir/"] {
        assert_eq!(kinds(path, &[]), all, "{path}");
    }
    assert_eq!(
        kinds("dir", &[("kind", s("link"))]),
        "dangling:l:0 link:l:0"
    );
    assert_eq!(kinds("dir", &[("kind", s("directory"))]), "sub:d:0");
    assert_eq!(kinds("empty", &[]), "");
    let path = |name: &str| vec![("path", on.at(name))];
    refuse(
        on,
        vec![
            ("nothing", &FS_LIST, path("none"), Code::FILE_NOT_FOUND),
            (
                "a link to nothing",
                &FS_LIST,
                path("dangling"),
                Code::FILE_NOT_FOUND,
            ),
            ("a link to itself", &FS_LIST, path("loop"), Code::FILE_ERROR),
            ("a file", &FS_LIST, path("file"), Code::WRONG_FILE_KIND),
            (
                "a named pipe",
                &FS_LIST,
                path("pipe"),
                Code::WRONG_FILE_KIND,
            ),
        ],
    );
}

/// The names in octal: not even the output of a program can hold them as
/// text. A file system that takes only text, as that of macOS, has none.
pub fn s4_4_a_name_that_is_not_text(on: &On) {
    for name in ["bad-\\377", ".\\377", "\\303"] {
        let made = on.sh(
            "mkdir -p dir && f=dir/$(printf \"$1\") && if touch \"$f\" 2>/dev/null; then echo made; fi",
            &[name],
        );
        if made.is_empty() {
            eprintln!("skipped: the file system takes only text");
            return;
        }
        on.refuses(name, &FS_LIST, &[("path", on.at("dir"))], Code::NOT_TEXT);
        on.sh("rm -rf dir", &[]);
    }
}

pub fn s4_5_a_dry_run_changes_nothing(on: &On) {
    const UNKNOWN: &str = r#"{"$unknown":true}"#;
    on.put("file", "old", 0o644);
    on.sh("mkdir dir && ln -s file link", &[]);
    let before = (on.names("."), on.get("file"), on.get("dir"));
    let path = |name: &str| ("path", on.at(name));
    let rows: [(&str, &'static dyn Operation, Vec<_>, &str); 12] = [
        ("a new file", &FILE, vec![path("new"), content("x")], "true"),
        (
            "another content",
            &FILE,
            vec![path("file"), content("x")],
            "true",
        ),
        (
            "the same content",
            &FILE,
            vec![path("file"), content("old")],
            "false",
        ),
        (
            "another mode",
            &FILE,
            vec![path("file"), mode(0o600)],
            "true",
        ),
        ("absent", &FILE, vec![path("file"), absent()], "true"),
        (
            "nothing is absent",
            &FILE,
            vec![path("none"), absent()],
            "false",
        ),
        ("a new directory", &DIRECTORY, vec![path("a/b")], "true"),
        ("a directory", &DIRECTORY, vec![path("dir")], "false"),
        (
            "an absent directory",
            &DIRECTORY,
            vec![path("dir"), absent()],
            "true",
        ),
        (
            "a new link",
            &LINK,
            vec![path("new"), ("to", s("x"))],
            "true",
        ),
        ("a link", &LINK, vec![path("link"), ("to", s("x"))], UNKNOWN),
        (
            "a process",
            &EXEC,
            vec![("cmd", strs(&["touch", &on.path("ran")]))],
            "null",
        ),
    ];
    for (row, op, args, changed) in rows {
        let ran = on.dry_run(op, &args);
        assert_eq!(ran.code(), "", "{row}: {}", ran.message());
        assert_eq!(
            ran.show(&["changed"]),
            format!("changed={changed}"),
            "{row}"
        );
        assert_eq!(
            (on.names("."), on.get("file"), on.get("dir")),
            before,
            "{row}"
        );
    }
}

pub fn s4_6_fs_bytes_reads_up_to_its_limit(on: &On) {
    on.put("file", b"\xff\0\r\n!", 0o644);
    on.put("large", "x".repeat((1 << 20) + 1), 0o644);
    on.sh("ln -s file link", &[]);
    for (name, limit) in [("file", None), ("file", Some(5)), ("link", Some(6))] {
        let mut args = vec![("path", on.at(name))];
        args.extend(limit.map(|l| ("limit", n(l))));
        let ran = on.keeps(name, &FS_BYTES, &args);
        assert_eq!(
            ran.field("output").as_bytes(),
            Some(&b"\xff\0\r\n!"[..]),
            "{limit:?}"
        );
    }
    let args = |name: &str, limit: Option<i64>| {
        let mut args = vec![("path", on.at(name))];
        args.extend(limit.map(|l| ("limit", n(l))));
        args
    };
    refuse(
        on,
        vec![
            (
                "one byte too much",
                &FS_BYTES,
                args("file", Some(4)),
                Code::DATA_TOO_LARGE,
            ),
            (
                "the limit 0",
                &FS_BYTES,
                args("file", Some(0)),
                Code::DATA_TOO_LARGE,
            ),
            (
                "more than 1 MiB",
                &FS_BYTES,
                args("large", None),
                Code::DATA_TOO_LARGE,
            ),
        ],
    );
}

pub fn s4_7_a_new_directory_and_those_on_the_way(on: &On) {
    on.put("file", "", 0o644);
    on.sh("mkdir have && ln -s have link && ln -s none dangling", &[]);
    let path = |name: &str| ("path", on.at(name));
    for (row, args, bits) in [
        ("a", vec![path("a")], 0o755),
        ("a/b/c", vec![path("a/b/c")], 0o755),
        ("have/x", vec![path("have/x"), mode(0o777)], 0o777),
        ("link/y", vec![path("link/y/"), mode(0o500)], 0o500),
    ] {
        on.changes(row, &DIRECTORY, &args);
        let found = on.get(row);
        assert_eq!((found.mode, found.uid), (bits, on.uid), "{row}");
    }
    // The mode that the machine gives a new directory.
    let plain = on.sh("mkdir plain && ls -ld plain | cut -c 1-10", &[]);
    assert_eq!(on.sh("ls -ld a/b | cut -c 1-10", &[]), plain);
    refuse(
        on,
        vec![
            (
                "a file on the way",
                &DIRECTORY,
                vec![path("file/x/y")],
                Code::WRONG_FILE_KIND,
            ),
            (
                "a file as the parent",
                &DIRECTORY,
                vec![path("file/x")],
                Code::WRONG_FILE_KIND,
            ),
        ],
    );
    // A directory gets the set-group-ID bit from its parent on Linux. The
    // ordinary mode of the child does not clear inherited special bits.
    on.sh(
        "mkdir shared && chmod 2755 shared && mkdir shared/plain",
        &[],
    );
    let inherited = on.get("shared/plain").mode & 0o7000;
    on.changes(
        "in a shared directory",
        &DIRECTORY,
        &[path("shared/x"), mode(0o750)],
    );
    assert_eq!(on.get("shared/x").mode, inherited | 0o750);
}

/// Checks explicit special bits, preservation by ordinary modes and
/// unchanged repeat requests, without changing the parent.
pub fn s4_7_explicit_special_bits_of_a_directory(on: &On) {
    on.sh("mkdir shared && chmod 2755 shared", &[]);
    let path = ("path", on.at("shared/team"));
    for (name, requested, expected) in [
        ("create with sticky bit only", 0o1770, 0o1770),
        ("replace sticky with set-group-ID", 0o2770, 0o2770),
        ("preserve set-group-ID with an ordinary mode", 0o750, 0o2750),
        ("add sticky to set-group-ID", 0o3750, 0o3750),
        ("clear set-group-ID and keep sticky", 0o1750, 0o1750),
        ("clear all special bits", 0o700, 0o700),
    ] {
        let argument = if requested == 0o750 {
            mode(requested)
        } else {
            ("fullMode", n(requested.into()))
        };
        let args = [path.clone(), argument];
        on.changes(name, &DIRECTORY, &args);
        assert_eq!(on.get("shared/team").mode, expected, "{name}");
        on.keeps(name, &DIRECTORY, &args);
        assert_eq!(on.get("shared").mode, 0o2755, "the parent stays");
    }
}

pub fn s4_7_a_directory_that_exists(on: &On) {
    on.put("file", "", 0o644);
    on.sh(
        "mkdir dir && chmod 2750 dir && mkfifo pipe && ln -s dir link && ln -s none dangling",
        &[],
    );
    let path = |name: &str| ("path", on.at(name));
    let (uid, gid) = (s(&on.uid.to_string()), s(&on.get("dir").gid.to_string()));
    on.keeps("no argument", &DIRECTORY, &[path("dir")]);
    on.keeps("a slash at the end", &DIRECTORY, &[path("dir/")]);
    on.keeps("the same mode", &DIRECTORY, &[path("dir"), mode(0o750)]);
    let owner = [path("dir"), ("owner", uid), ("group", gid)];
    on.keeps("the same owner", &DIRECTORY, &owner);
    assert_eq!(on.get("dir").mode, 0o2750);
    on.changes("another mode", &DIRECTORY, &[path("dir"), mode(0o700)]);
    assert_eq!(on.get("dir").mode, 0o2700, "the bits above 0o777 stay");
    refuse(
        on,
        vec![
            (
                "a file",
                &DIRECTORY,
                vec![path("file")],
                Code::WRONG_FILE_KIND,
            ),
            (
                "a named pipe",
                &DIRECTORY,
                vec![path("pipe")],
                Code::WRONG_FILE_KIND,
            ),
            (
                "a link to a directory",
                &DIRECTORY,
                vec![path("link")],
                Code::WRONG_FILE_KIND,
            ),
            (
                "a link with a slash",
                &DIRECTORY,
                vec![path("link/")],
                Code::WRONG_FILE_KIND,
            ),
            (
                "a link to nothing",
                &DIRECTORY,
                vec![path("dangling")],
                Code::WRONG_FILE_KIND,
            ),
        ],
    );
}

/// Steps that run at the same time, or two runs, can make the same directory
/// between the look of `directory` and its `mkdir`. Each one goes on with the
/// directory that it finds then.
pub fn s4_7_a_directory_that_another_writer_makes(on: &On) {
    // Without a shell the time between the two is short.
    let rounds = if on.local { 100 } else { 8 };
    for round in 0..rounds {
        let top = format!("top{round}");
        let below = format!("{top}/logs");
        let start = Barrier::new(3);
        std::thread::scope(|scope| {
            for name in [&top, &top, &below] {
                let start = &start;
                scope.spawn(move || {
                    let args = [("path", on.at(name)), mode(0o750)];
                    start.wait();
                    let ran = on.run(&DIRECTORY, &args);
                    assert_eq!(
                        ran.show(&["status", "outcome"]),
                        "status=\"success\" outcome=\"completed\"",
                        "{name}: {}",
                        ran.message()
                    );
                });
            }
        });
        for name in [&top, &below] {
            assert_eq!(on.get(name).mode, 0o750, "{name}");
        }
    }
}

/// A directory on the way that was made is a change, also if the next one
/// fails.
pub fn s4_7_a_failure_after_a_directory_on_the_way(on: &On) {
    let name = "n".repeat(300);
    let path = |start: &str| ("path", on.at(&format!("{start}{name}/last")));
    on.sh("mkdir have", &[]);
    for (start, changed) in [("have/", false), ("one/two/", true)] {
        let ran = on.run(&DIRECTORY, &[path(start)]);
        assert_eq!(
            format!("{} {}", ran.show(&["outcome", "changed"]), ran.code()),
            format!(
                "outcome=\"completed\" changed={changed} {}",
                Code::FILE_ERROR
            ),
            "{start}: {}",
            ran.message()
        );
        assert!(on.names(start).is_empty(), "{start}");
    }
}

pub fn s4_7_an_absent_directory(on: &On) {
    on.put("file", "", 0o644);
    on.sh(
        "mkdir empty slash full hidden linked && touch full/x hidden/.x && ln -s none linked/x \
         && ln -s empty link && mkfifo pipe",
        &[],
    );
    let args = |name: &str| vec![("path", on.at(name)), absent()];
    refuse(
        on,
        vec![
            (
                "one with a file",
                &DIRECTORY,
                args("full"),
                Code::FILE_ERROR,
            ),
            (
                "one with a hidden file",
                &DIRECTORY,
                args("hidden"),
                Code::FILE_ERROR,
            ),
            (
                "one with a link to nothing",
                &DIRECTORY,
                args("linked"),
                Code::FILE_ERROR,
            ),
            ("a file", &DIRECTORY, args("file"), Code::WRONG_FILE_KIND),
            (
                "a named pipe",
                &DIRECTORY,
                args("pipe"),
                Code::WRONG_FILE_KIND,
            ),
            (
                "a link to a directory",
                &DIRECTORY,
                args("link"),
                Code::WRONG_FILE_KIND,
            ),
            (
                "a link with a slash",
                &DIRECTORY,
                args("link/"),
                Code::WRONG_FILE_KIND,
            ),
        ],
    );
    on.changes("an empty directory", &DIRECTORY, &args("empty"));
    on.changes("a slash at the end", &DIRECTORY, &args("slash/"));
    for name in ["none", "none/x", "file/x"] {
        on.keeps(name, &DIRECTORY, &args(name));
    }
}

/// The text of a link is compared and kept as it is.
pub fn s4_8_link_makes_and_replaces_a_link(on: &On) {
    on.put("file", "", 0o644);
    on.sh("mkdir dir && mkfifo pipe && ln -s none old", &[]);
    let long = "\u{20ac}".repeat(85);
    let args = |name: &str, to: &str| vec![("path", on.at(name)), ("to", s(to))];
    for to in [
        "file",
        "dir",
        "./dir",
        "dir/",
        "/no/such/file",
        "../x",
        "-n",
        "a  b",
        "$HOME",
        "x\n",
        "\u{e9}",
    ] {
        for name in ["old", "dir/link", &long] {
            on.changes(to, &LINK, &args(name, to));
            assert_eq!(on.target(name), to, "{name}");
        }
    }
    let found = on.get("dir/link");
    assert_eq!(found.uid, on.uid, "it belongs to the user of the session");
    assert_eq!(on.names("dir"), ["link"], "nothing went into the directory");
    refuse(
        on,
        vec![
            ("a file", &LINK, args("file", "x"), Code::WRONG_FILE_KIND),
            (
                "a directory",
                &LINK,
                args("dir", "x"),
                Code::WRONG_FILE_KIND,
            ),
            (
                "a named pipe",
                &LINK,
                args("pipe", "x"),
                Code::WRONG_FILE_KIND,
            ),
            (
                "in a missing directory",
                &LINK,
                args("none/link", "x"),
                Code::FILE_NOT_FOUND,
            ),
            (
                "in a file",
                &LINK,
                args("file/link", "x"),
                Code::FILE_NOT_FOUND,
            ),
        ],
    );
}

pub fn s5_2_random_string_keeps_its_value_in_a_file(on: &On) {
    let args = |name: &str| vec![("length", n(12)), ("path", on.at(name))];
    let first = on.changes("a new value", &RANDOM_STRING, &args("value"));
    let value = first.field("output").as_str().unwrap().to_owned();
    assert_eq!(value.len(), 12);
    let found = on.get("value");
    assert_eq!(
        (found.text(), found.mode),
        (format!("{value}\n").as_str(), 0o600)
    );
    let again = on.keeps("the same value", &RANDOM_STRING, &args("value"));
    assert_eq!(again.field("output"), &s(&value));

    let with_mode = [args("shared"), vec![mode(0o644)]].concat();
    on.changes("a mode", &RANDOM_STRING, &with_mode);
    assert_eq!(on.get("shared").mode, 0o644);
    on.put("mine", "my own\n\n", 0o4640);
    on.sh(
        "ln -s mine link && ln -s none dangling && mkdir dir && mkfifo pipe",
        &[],
    );
    let before = on.get("mine");
    for name in ["mine", "link"] {
        let ran = on.keeps(
            name,
            &RANDOM_STRING,
            &[args(name), vec![mode(0o600)]].concat(),
        );
        assert_eq!(ran.field("output"), &s("my own\n"), "{name}");
        assert_eq!(on.get("mine"), before, "{name}");
    }
    on.put("empty", "\n", 0o644);
    on.put("bytes", b"\xff", 0o644);
    refuse(
        on,
        vec![
            (
                "a file without a value",
                &RANDOM_STRING,
                args("empty"),
                Code::FILE_ERROR,
            ),
            (
                "a file that is not text",
                &RANDOM_STRING,
                args("bytes"),
                Code::NOT_TEXT,
            ),
            (
                "a directory",
                &RANDOM_STRING,
                args("dir"),
                Code::WRONG_FILE_KIND,
            ),
            (
                "a named pipe",
                &RANDOM_STRING,
                args("pipe"),
                Code::WRONG_FILE_KIND,
            ),
            (
                "a link to nothing",
                &RANDOM_STRING,
                args("dangling"),
                Code::WRONG_FILE_KIND,
            ),
            (
                "in a missing directory",
                &RANDOM_STRING,
                args("no/x"),
                Code::FILE_NOT_FOUND,
            ),
        ],
    );
}

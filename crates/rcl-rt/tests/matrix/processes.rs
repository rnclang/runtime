//! The rules of operations.md, chapters 2 and 3, about processes, and what
//! sessions.md, section 5.1, adds for a machine behind a session.

use std::time::{Duration, Instant};

use rcl_rt::Code;
use rcl_rt::clock::{Clock, ManualClock, SystemClock, Watch};
use rcl_rt::host::{ExecRequest, Exit, Stream};
use rcl_rt::op::{EXEC, FILE, FS_STAT, PROBE};
use rcl_rt::value::Value;

use crate::on::{Args, On, SECOND, endless, env, n, s, strs};

/// A text with what a shell would change.
const ODD: &str = "it's a \"test\" $HOME `id` $(id) \\ * ? ~ é\t\n end\n";

const RESULT: [&str; 7] = [
    "status", "outcome", "changed", "exitCode", "stdout", "stderr", "text",
];

/// `exec cmd`, which has to end with the code 0. Gives its output.
#[track_caller]
fn output(on: &On, row: &str, cmd: &[&str], args: Args<'_>) -> String {
    let mut all = vec![("cmd", strs(cmd))];
    all.extend(args.iter().cloned());
    let ran = on.run(&EXEC, &all);
    assert_eq!(ran.code(), "", "{row}: {}", ran.message());
    ran.field("stdout").as_str().unwrap().to_owned()
}

/// `exec` with rows of arguments and the fields of the result.
#[track_caller]
fn results(on: &On, rows: &[(&str, Args<'_>, &str)]) {
    for (row, args, want) in rows {
        let ran = on.run(&EXEC, args);
        let got = format!("{} {}", ran.show(&RESULT), ran.code());
        assert_eq!(got.trim_end(), *want, "{row}: {}", ran.message());
    }
}

/// A path that is not absolute has one meaning for the operations on files,
/// for `workdir`, for `creates` and for the process itself: it starts at the
/// working directory of the engine, or at the home directory of the user of
/// the session (sessions.md, section 5.2).
pub fn s2_a_relative_path_starts_at_the_directory_of_the_session(on: &On) {
    let start = output(on, "pwd", &["sh", "-c", "pwd -P"], &[]);
    let up = start
        .trim_end()
        .split('/')
        .filter(|p| !p.is_empty())
        .count();
    let dir = format!("{}{}", "../".repeat(up), &on.dir[1..]);
    let file = format!("{dir}/file");
    on.changes("file", &FILE, &[("path", s(&file)), ("content", s("text"))]);
    assert_eq!(on.get("file").text(), "text");
    assert_eq!(output(on, "the process", &["cat", &file], &[]), "text");
    let ran = on.keeps("fs.stat", &FS_STAT, &[("path", s(&file))]);
    let info = ran.field("output").as_record().unwrap();
    assert_eq!(info.field("path"), Some(&s(&file)));
    let workdir = [("workdir", s(&dir))];
    assert_eq!(output(on, "workdir", &["cat", "file"], &workdir), "text");
    // workdir is for the process only.
    let args = [
        ("cmd", strs(&["false"])),
        ("workdir", s("/")),
        ("creates", s(&file)),
    ];
    let ran = on.run(&EXEC, &args);
    assert_eq!(ran.show(&["status"]), "status=\"skipped\"");
}

pub fn s3_1_the_elements_of_cmd_arrive_as_they_are(on: &On) {
    let long = "x".repeat(100_000);
    let args = ["", "-n", "--", ODD, "a\\nb", "%s", "", &long, "end"];
    let mut cmd = vec!["printf", "%s|"];
    cmd.extend(args);
    let want = format!("{}|", args.join("|"));
    // Not assert_eq: a difference would print the long element.
    let got = output(on, "the arguments", &cmd, &[]);
    assert!(got == want, "{:?}", got.replace(&long, "LONG"));
    let first = output(on, "the first element", &["sh", "-c", "echo \"$0\""], &[]);
    assert_eq!(first, "sh\n");
    // An entry of PATH that is not absolute is skipped. A shell would not
    // skip it, and a machine behind one can give the path of the program if
    // the entry holds a file of that name (sessions.md, section 5.1).
    let path = [
        ("env", env(&[("PATH", ":rel:/usr/bin:/bin")])),
        ("workdir", s(&on.dir)),
    ];
    let cmd = ["sh", "-c", "echo \"$0\""];
    assert_eq!(output(on, "relative entries", &cmd, &path), "sh\n");
    on.put("sh", "#!/bin/sh\necho wrong\n", 0o755);
    let first = output(on, "a file in one", &cmd, &path);
    let name = first.trim_end();
    assert!(
        name == "sh" || !on.local && ["/usr/bin/sh", "/bin/sh"].contains(&name),
        "{first}"
    );
    // A program with the name of a command that the shell has itself. The
    // shell of BusyBox runs another tool by that name.
    let script = "mkdir bin; case $(readlink -f /bin/sh) in *busybox) ;; *) ln -s /bin/sh bin/printf; echo made ;; esac";
    if on.sh(script, &[]) == "made\n" {
        let path = [("env", env(&[("PATH", &on.path("bin"))]))];
        let cmd = ["printf", "-c", "echo \"$0\""];
        assert_eq!(output(on, "a builtin", &cmd, &path), "printf\n");
    }
}

pub fn s3_1_a_path_is_relative_to_the_working_directory(on: &On) {
    on.sh("mkdir sub", &[]);
    on.put("sub/prog", "#!/bin/sh\necho \"ran $1\"\n", 0o755);
    on.sh("ln -s sub/prog link", &[]);
    let absolute = on.path("sub/prog");
    let rows = [
        ("in the working directory", "./prog", Some("sub")),
        ("below it", "sub/prog", Some("")),
        ("through a link", "./link", Some("")),
        ("an absolute path", absolute.as_str(), Some("/")),
        ("an absolute path without workdir", absolute.as_str(), None),
    ];
    for (row, program, workdir) in rows {
        let args: Vec<_> = workdir
            .map(|dir| {
                (
                    "workdir",
                    s(&if dir == "/" { "/".into() } else { on.path(dir) }),
                )
            })
            .into_iter()
            .collect();
        assert_eq!(
            output(on, row, &[program, "it"], &args),
            "ran it\n",
            "{row}"
        );
    }
}

/// `PATH` is that of the process. An entry that is empty or relative is
/// skipped, and so are a directory and a file without a permission to
/// execute it.
pub fn s3_1_the_path_of_the_process_finds_the_program(on: &On) {
    on.sh("mkdir -p rel dir/prog plain first second", &[]);
    for (place, mode) in [
        ("prog", 0o755),
        ("rel/prog", 0o755),
        ("plain/prog", 0o644),
        ("first/prog", 0o755),
        ("second/prog", 0o755),
    ] {
        on.put(place, format!("#!/bin/sh\necho {place}\n"), mode);
    }
    let path = |entries: &[&str]| {
        let entries: Vec<String> = entries
            .iter()
            .map(|e| match e.strip_prefix('@') {
                Some(dir) => on.path(dir),
                None => (*e).to_owned(),
            })
            .collect();
        env(&[("PATH", &entries.join(":"))])
    };
    let workdir = ("workdir", s(&on.dir));
    let args = |entries: &[&str]| vec![("env", path(entries)), workdir.clone()];
    let entries = [
        "", "rel", ".", "@none", "@dir", "@plain", "@first", "@second",
    ];
    assert_eq!(
        output(on, "the first that fits", &["prog"], &args(&entries)),
        "first/prog\n"
    );
    for (row, entries) in [
        ("only empty and relative entries", &["", "rel", "."][..]),
        ("only a directory and a plain file", &["@dir", "@plain"]),
        ("an empty PATH", &[]),
    ] {
        let mut all = args(entries);
        all.push(("cmd", strs(&["prog"])));
        on.refuses(row, &EXEC, &all, Code::PROGRAM_NOT_FOUND);
    }
}

/// A program that is not found and one that cannot be started are told
/// apart from a program that ends with 126 or 127.
pub fn s3_1_a_program_that_cannot_start(on: &On) {
    on.sh(
        "mkdir dir locked && chmod 000 locked && mkfifo pipe && chmod 755 pipe",
        &[],
    );
    on.put("plain", "#!/bin/sh\n", 0o644);
    on.put("lost", "#!/no/such/interpreter\n", 0o755);
    on.put("lines", "#!/bin/sh\r\ntrue\r\n", 0o755);
    on.put("bare", "echo ran\n", 0o755);
    on.put("empty", "", 0o755);
    on.put("bytes", b"\x01\x02\x03\0\x01garbage\n", 0o755);
    on.sh("ln -s none dangling", &[]);
    let cmd = |program: &str| ("cmd", strs(&[program]));
    let within = |dir: &str| ("workdir", on.at(dir));
    let rows = [
        (
            "a name that is not in PATH",
            vec![cmd("rcl-no-such-program")],
            Code::PROGRAM_NOT_FOUND,
        ),
        (
            "a path to nothing",
            vec![cmd("/no/such/program")],
            Code::PROGRAM_NOT_FOUND,
        ),
        (
            "a path that leaves the directory",
            vec![cmd("./sh"), within("dir")],
            Code::PROGRAM_NOT_FOUND,
        ),
        (
            "a directory",
            vec![cmd(&on.path("dir"))],
            Code::START_FAILED,
        ),
        (
            "a named pipe",
            vec![cmd(&on.path("pipe"))],
            Code::START_FAILED,
        ),
        (
            "a file that may not be executed",
            vec![cmd(&on.path("plain"))],
            Code::START_FAILED,
        ),
        (
            "a script whose interpreter does not exist",
            vec![cmd(&on.path("lost"))],
            Code::START_FAILED,
        ),
        (
            "a script whose first line ends with a carriage return",
            vec![cmd(&on.path("lines"))],
            Code::START_FAILED,
        ),
        // The system refuses these files, and a shell would run them.
        (
            "a script without a line #!",
            vec![cmd(&on.path("bare"))],
            Code::START_FAILED,
        ),
        (
            "such a script by its name",
            vec![cmd("bare"), ("env", env(&[("PATH", &on.dir)]))],
            Code::START_FAILED,
        ),
        (
            "an empty file",
            vec![cmd(&on.path("empty"))],
            Code::START_FAILED,
        ),
        (
            "bytes that are no program",
            vec![cmd(&on.path("bytes"))],
            Code::START_FAILED,
        ),
        (
            "a script whose interpreter does not exist, in PATH",
            vec![cmd("lost"), ("env", env(&[("PATH", &on.dir)]))],
            Code::START_FAILED,
        ),
        (
            "a link to nothing",
            vec![cmd(&on.path("dangling"))],
            Code::START_FAILED,
        ),
        (
            "a working directory that does not exist",
            vec![cmd("true"), within("none")],
            Code::START_FAILED,
        ),
        (
            "a working directory that is a file",
            vec![cmd("true"), within("plain")],
            Code::START_FAILED,
        ),
    ];
    for (row, args, code) in rows {
        let ran = on.refuses(row, &EXEC, &args, code);
        assert_eq!(
            ran.show(&["exitCode", "stdout", "stderr", "text"]),
            "exitCode=- stdout=- stderr=- text=-",
            "{row}"
        );
    }
    let ran = on.run(&EXEC, &[cmd(&on.path("bare"))]);
    assert!(
        ran.message().contains("Name its interpreter"),
        "{}",
        ran.message()
    );
    // A file that starts like a binary and that the system refuses, with
    // lines that a shell could run. The shell of another machine may try it
    // (sessions.md, section 5.1).
    if on.local {
        let lines = format!("\necho ran >'{}'\nexit 0\n", on.path("ran"));
        for (row, start) in [
            ("a binary of Linux", b"\x7fELF"),
            ("a binary of macOS", b"\xcf\xfa\xed\xfe"),
        ] {
            on.put("binary", [start, lines.as_bytes()].concat(), 0o755);
            on.refuses(row, &EXEC, &[cmd(&on.path("binary"))], Code::START_FAILED);
            assert!(on.found("ran").is_none(), "{row}: a shell ran it");
        }
    }
    if !on.is_root() {
        let args = [cmd("true"), within("locked")];
        on.refuses(
            "a working directory that may not be used",
            &EXEC,
            &args,
            Code::START_FAILED,
        );
    }
}

/// The entries are added to the environment of the session, and nothing of
/// the runtime is.
pub fn s3_2_the_entries_of_env_are_added(on: &On) {
    let entries = [
        ("RCL_A", ODD),
        ("RCL_EMPTY", ""),
        ("HOME", "/another home"),
        ("IFS", ":"),
        ("lower_1", "line\n\n"),
    ];
    let show = "printf '%s|' \"$RCL_A\" \"${RCL_EMPTY-unset}\" \"$HOME\" \"$lower_1\"";
    let got = output(on, "values", &["sh", "-c", show], &[("env", env(&entries))]);
    assert_eq!(got, format!("{ODD}||/another home|line\n\n|"));

    let names = |args: Args<'_>| -> Vec<String> {
        // These belong to the shell or to one call of sudo.
        let own = ["_", "PWD", "OLDPWD", "SHLVL", "SUDO_COMMAND"];
        let all = output(on, "env", &["env"], args);
        let mut names: Vec<String> = all
            .lines()
            .filter_map(|l| l.split_once('=').map(|(name, _)| name.to_owned()))
            .filter(|name| !own.contains(&name.as_str()))
            .collect();
        names.sort();
        names
    };
    let before = names(&[]);
    assert!(
        !before.iter().any(|name| name.starts_with("rcl_")),
        "{before:?}"
    );
    let mut after = names(&[("env", env(&[("RCL_ONE", "1")]))]);
    after.retain(|name| name != "RCL_ONE");
    assert_eq!(after, before);

    // A shell cannot set these variables, and their values must not be on a
    // command line, so a machine behind a shell refuses them before the
    // start (sessions.md, section 5.1).
    for name in ["A.B", "UID"] {
        let args = [("cmd", strs(&["env"])), ("env", env(&[(name, "value")]))];
        let ran = on.run(&EXEC, &args);
        if on.local {
            assert_eq!(ran.code(), "", "{name}");
            let out = ran.field("stdout").as_str().unwrap();
            assert!(out.lines().any(|l| l == format!("{name}=value")), "{out}");
        } else {
            assert_eq!(ran.show(&["outcome"]), "outcome=\"notStarted\"", "{name}");
            assert_eq!(ran.code(), Code::OPERATION_FAILED.to_string(), "{name}");
        }
    }
}

pub fn s3_2_the_working_directory(on: &On) {
    on.sh("mkdir 'a dir' -- -dir && ln -s 'a dir' link", &[]);
    let pwd = ["sh", "-c", "pwd -P"];
    for (row, dir, want) in [
        ("a directory", "a dir", "a dir"),
        ("a link to one", "link", "a dir"),
        ("a name that looks like an option", "-dir", "-dir"),
    ] {
        let got = output(on, row, &pwd, &[("workdir", on.at(dir))]);
        assert_eq!(got, format!("{}\n", on.path(want)), "{row}");
    }
    assert_eq!(output(on, "the root", &pwd, &[("workdir", s("/"))]), "/\n");
}

/// The input is what was given and then its end, and never a terminal.
pub fn s3_2_the_input_arrives_and_ends(on: &On) {
    let input = "some input\nwith rclmark-0 lines\n\nand no line feed";
    let count = ["sh", "-c", "echo $(wc -c)"];
    let long = "0123456789".repeat(100_000);
    let rows: [(&str, &[&str], Option<Value>, &str); 7] = [
        ("a text", &["cat"], Some(s(input)), input),
        ("an empty text", &["cat"], Some(s("")), ""),
        ("no input", &["cat"], None, ""),
        ("a long text", &count, Some(s(&long)), "1000000\n"),
        (
            "bytes",
            &count,
            Some(Value::bytes(vec![0, 0xff, b'\n', 0])),
            "4\n",
        ),
        (
            "a process that reads nothing",
            &["true"],
            Some(s(&long)),
            "",
        ),
        (
            "a process that reads a part",
            &["head", "-c", "2"],
            Some(s(&long)),
            "01",
        ),
    ];
    for (row, cmd, stdin, want) in rows {
        let args: Vec<_> = stdin.map(|v| ("stdin", v)).into_iter().collect();
        assert_eq!(output(on, row, cmd, &args), want, "{row}");
    }
    let terminal = "for i in 0 1 2; do if [ -t $i ]; then echo $i >&2; exit 1; fi; done";
    output(on, "no terminal", &["sh", "-c", terminal], &[]);
}

pub fn s3_3_the_outputs_are_separate_and_complete(on: &On) {
    let long = "head -c 300000 /dev/zero; head -c 300000 /dev/zero >&2";
    let ran = on.run(&EXEC, &[("cmd", strs(&["sh", "-c", long]))]);
    let sizes = ["stdout", "stderr"].map(|f| ran.field(f).as_str().unwrap().len());
    assert_eq!(sizes, [300_000, 300_000], "{}", ran.message());
    results(
        on,
        &[(
            "bytes that are not valid, line ends, and a byte order mark",
            &[(
                "cmd",
                strs(&["printf", "\\357\\273\\277a\\377b\\r\\n \\t\\n"]),
            )],
            "status=\"success\" outcome=\"completed\" changed=null exitCode=0 \
             stdout=\"\u{feff}a\u{fffd}b\\r\\n \\t\\n\" stderr=\"\" text=\"\u{feff}a\u{fffd}b\"",
        )],
    );
}

/// The operation ends when both outputs were read to their end, also after
/// the end of the process.
pub fn s3_3_the_outputs_are_read_to_their_end(on: &On) {
    let script = "(sleep 1; echo late; echo late >&2) & echo early";
    let ran = on.run(&EXEC, &[("cmd", strs(&["sh", "-c", script]))]);
    assert_eq!(
        ran.show(&["exitCode", "stdout", "stderr"]),
        r#"exitCode=0 stdout="early\nlate\n" stderr="late\n""#
    );
}

pub fn s3_4_the_result_says_how_the_process_ended(on: &On) {
    let script = |text: &str| ("cmd", strs(&["sh", "-c", text]));
    results(
        on,
        &[
            (
                "0",
                &[script("echo out; echo err >&2")],
                r#"status="success" outcome="completed" changed=null exitCode=0 stdout="out\n" stderr="err\n" text="out""#,
            ),
            (
                "a code in okCodes",
                &[
                    script("printf 'a \\n\\n'; exit 3"),
                    ("okCodes", Value::list(vec![n(0), n(3)])),
                    ("readOnly", Value::TRUE),
                ],
                r#"status="success" outcome="completed" changed=false exitCode=3 stdout="a \n\n" stderr="" text="a""#,
            ),
            (
                "0 outside okCodes",
                &[script(":"), ("okCodes", Value::list(vec![n(3)]))],
                r#"status="failed" outcome="completed" changed=null exitCode=0 stdout="" stderr="" text="" RCL5101"#,
            ),
            (
                "a signal",
                &[script("echo out; kill -KILL $$"), ("readOnly", Value::TRUE)],
                r#"status="failed" outcome="completed" changed=false exitCode=null stdout="out\n" stderr="" text="out" RCL5104"#,
            ),
        ],
    );
    // 125 to 127 and 255 mean something to a shell, to sudo or to ssh, and
    // 143 is what a shell makes of the signal 15.
    for code in [1, 125, 126, 127, 143, 255] {
        let ran = on.run(&EXEC, &[script(&format!("exit {code}"))]);
        assert_eq!(
            format!("{} {}", ran.show(&["exitCode"]), ran.code()),
            format!("exitCode={code} RCL5101")
        );
    }
    // A program that ran is not one that did not start, whatever it leaves at
    // its path.
    let gone = "#!/bin/sh\nprintf '#!/no/such\\n' >new && chmod 755 new && mv new \"$0\"\n\
                echo ran >&2; exit 127\n";
    on.put("gone", gone, 0o755);
    let ran = on.run(
        &EXEC,
        &[("cmd", strs(&[&on.path("gone")])), ("workdir", on.at("."))],
    );
    assert_eq!(
        format!(
            "{} {}",
            ran.show(&["outcome", "exitCode", "stderr"]),
            ran.code()
        ),
        "outcome=\"completed\" exitCode=127 stderr=\"ran\\n\" RCL5101",
        "{}",
        ran.message()
    );
    let ran = on.run(&EXEC, &[script("kill -TERM $$")]);
    assert_eq!(
        ran.code(),
        Code::ENDED_BY_SIGNAL.to_string(),
        "{}",
        ran.message()
    );
}

/// Runs a process that starts a child, prints the ids of both and never
/// ends. Calls `stop` when the ids have come, so the start of the process
/// can take any time. Then neither of the two is left.
fn endless_process(on: &On, watch: &Watch<'_>, code: Code, stop: &mut dyn FnMut()) {
    let request = ExecRequest {
        cmd: [
            "sh",
            "-c",
            "sleep 300 & echo $$ $!; echo err >&2; wait; sleep 300",
        ]
        .map(str::to_owned)
        .to_vec(),
        ..ExecRequest::default()
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut stopped = None;
    let result = on
        .machine
        .exec(&request, watch, &mut |stream, bytes| {
            match stream {
                Stream::Stdout => out.extend_from_slice(bytes),
                Stream::Stderr => err.extend_from_slice(bytes),
            }
            if stopped.is_none() && out.ends_with(b"\n") && err == b"err\n" {
                stopped = Some(Instant::now());
                stop();
            }
        })
        .unwrap();
    let took = stopped.expect("the process printed its ids").elapsed();
    assert!(took < Duration::from_secs(60), "{took:?}");
    assert_eq!(result.stopped, Some(code));
    assert!(!matches!(result.exit, Exit::Code(_)), "{:?}", result.exit);
    assert!(!result.alone, "the machine ends the group of the process");
    assert_eq!((&result.stdout, &result.stderr), (&out, &err));

    // The machine looks for the two itself: they can belong to another user
    // or run on another host. A process that ended and that nobody waits
    // for, as in some containers, counts as ended.
    let script = "\
        for p; do
            if [ -r /proc/$p/stat ]; then
                s=$(cat /proc/$p/stat 2>/dev/null)
                case ${s##*) } in Z* | '') ;; *) echo $p ;; esac
            elif kill -0 $p 2>/dev/null; then
                echo $p
            fi
        done";
    let ids = String::from_utf8(out).unwrap();
    let ids: Vec<&str> = ids.split_whitespace().collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let left = on.sh(script, &ids);
        if left.is_empty() {
            return;
        }
        assert!(Instant::now() < until, "left of {ids:?}: {left}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn s3_5_a_deadline_ends_the_process_and_its_child(on: &On) {
    let clock = ManualClock::new(SystemClock::new().now());
    let watch = Watch {
        clock: &clock,
        deadline: Some(SECOND),
    };
    endless_process(on, &watch, Code::TIMEOUT, &mut || clock.advance(SECOND));
}

pub fn s3_5_a_cancellation_ends_the_process_and_its_child(on: &On) {
    let clock = SystemClock::new();
    let canceler = clock.canceler();
    endless_process(on, &endless(&clock), Code::CANCELED, &mut || {
        canceler.request()
    });
}

/// The outcome of a process that did not end in time is unknown.
pub fn s3_5_the_result_keeps_what_was_read(on: &On) {
    for (read_only, changed) in [(false, "null"), (true, "false")] {
        let args = [
            ("cmd", strs(&["sh", "-c", "echo early; sleep 300"])),
            ("readOnly", Value::bool(read_only)),
        ];
        let ran = on.run_until_output(&EXEC, &args);
        assert_eq!(
            format!("{} {}", ran.show(&RESULT), ran.code()),
            format!(
                "status=\"failed\" outcome=\"unknown\" changed={changed} exitCode=null \
                 stdout=\"early\\n\" stderr=\"\" text=\"early\" RCL5003"
            ),
            "{}",
            ran.message()
        );
    }
}

/// A link to nothing is something. `creates` is tested first.
pub fn s3_6_creates_and_removes_skip_the_process(on: &On) {
    on.put("file", "", 0o644);
    on.sh("ln -s nothing dangling", &[]);
    let creates = |name: &str| ("creates", on.at(name));
    let removes = |name: &str| ("removes", on.at(name));
    for (row, args, skipped) in [
        ("creates nothing", vec![creates("none")], false),
        ("creates a file", vec![creates("file")], true),
        ("creates a link to nothing", vec![creates("dangling")], true),
        (
            "creates a path through a file",
            vec![creates("file/x")],
            false,
        ),
        ("removes nothing", vec![removes("none")], true),
        ("removes a file", vec![removes("file")], false),
        (
            "removes a link to nothing",
            vec![removes("dangling")],
            false,
        ),
        (
            "both do not skip",
            vec![creates("none"), removes("file")],
            false,
        ),
        (
            "creates skips",
            vec![creates("file"), removes("file")],
            true,
        ),
        (
            "removes skips",
            vec![creates("none"), removes("none")],
            true,
        ),
    ] {
        let mut all = vec![("cmd", strs(&["true"]))];
        all.extend(args);
        let ran = on.run(&EXEC, &all);
        let want = if skipped {
            r#"status="skipped" outcome="notStarted" changed=false exitCode=-"#
        } else {
            r#"status="success" outcome="completed" changed=null exitCode=0"#
        };
        let got = ran.show(&["status", "outcome", "changed", "exitCode"]);
        assert_eq!(got, want, "{row}: {}", ran.message());
    }
    let made = [("cmd", strs(&["touch", &on.path("made")])), creates("made")];
    assert_eq!(
        on.run(&EXEC, &made).show(&["status"]),
        r#"status="success""#
    );
    assert_eq!(
        on.run(&EXEC, &made).show(&["status"]),
        r#"status="skipped""#
    );
    if !on.is_root() {
        on.sh("mkdir locked && chmod 000 locked", &[]);
        let ran = on.run(&EXEC, &[("cmd", strs(&["true"])), creates("locked/file")]);
        assert_eq!(
            format!(
                "{} {}",
                ran.show(&["status", "outcome", "changed"]),
                ran.code()
            ),
            r#"status="failed" outcome="notStarted" changed=false RCL5202"#,
            "a check that fails"
        );
    }
}

/// The plan holds `sh` as an `exec` with these elements and variables.
pub fn s3_7_sh_is_an_exec_of_the_shell(on: &On) {
    let sh = |script: &str| ("cmd", strs(&["sh", "-e", "-c", script]));
    let vars = ("env", env(&[("name", "it's $HOME")]));
    results(
        on,
        &[
            (
                "the variables and the input of the script",
                &[
                    sh("printf '%s: ' \"$name\"\ncat"),
                    vars,
                    ("stdin", s("input")),
                ],
                r#"status="success" outcome="completed" changed=null exitCode=0 stdout="it's $HOME: input" stderr="" text="it's $HOME: input""#,
            ),
            (
                "a command that fails ends the script",
                &[sh("echo one\nsh -c 'exit 4'\necho two")],
                r#"status="failed" outcome="completed" changed=null exitCode=4 stdout="one\n" stderr="" text="one" RCL5101"#,
            ),
            (
                "the condition of an if does not",
                &[sh("if false; then echo one; fi\nfalse || echo two")],
                r#"status="success" outcome="completed" changed=null exitCode=0 stdout="two\n" stderr="" text="two""#,
            ),
        ],
    );
    let ran = on.run(&EXEC, &[sh("rcl-no-such-program 2>/dev/null")]);
    assert_eq!(
        format!("{} {}", ran.show(&["exitCode"]), ran.code()),
        "exitCode=127 RCL5101",
        "a command that is not found inside the script"
    );
}

pub fn s3_8_a_probe_accepts_every_exit_code(on: &On) {
    let fields = ["status", "changed", "exitCode", "ok", "stdout"];
    let script = |text: &str| strs(&["sh", "-c", text]);
    for (row, cmd, want) in [
        (
            "0",
            script("echo yes"),
            r#"status="success" changed=false exitCode=0 ok=true stdout="yes\n""#,
        ),
        (
            "another code",
            script("exit 127"),
            r#"status="success" changed=false exitCode=127 ok=false stdout="""#,
        ),
        (
            "a signal",
            script("kill -KILL $$"),
            r#"status="failed" changed=false exitCode=null ok=- stdout="" RCL5104"#,
        ),
        (
            "a missing program",
            strs(&["rcl-no-such-program"]),
            r#"status="failed" changed=false exitCode=- ok=- stdout=- RCL5102"#,
        ),
    ] {
        let ran = on.run(&PROBE, &[("cmd", cmd)]);
        let got = format!("{} {}", ran.show(&fields), ran.code());
        assert_eq!(got.trim_end(), want, "{row}");
    }
}

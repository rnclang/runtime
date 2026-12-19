//! The machine `local` with real processes.

use rcl_rt::Code;
use rcl_rt::host::local::Local;
use rcl_rt::host::{ExecRequest, Exit, Machine, Progress};

fn request(cmd: &[&str]) -> ExecRequest {
    ExecRequest {
        cmd: cmd.iter().map(|s| (*s).to_owned()).collect(),
        ..ExecRequest::default()
    }
}

/// A command and what the process does: its exit, its standard output and
/// its standard error.
type Row = (&'static [&'static str], Exit, &'static [u8], &'static [u8]);

#[test]
fn exit_codes_and_outputs() {
    let rows: [Row; 5] = [
        (&["true"], Exit::Code(0), b"", b""),
        (&["false"], Exit::Code(1), b"", b""),
        (&["sh", "-c", "exit 42"], Exit::Code(42), b"", b""),
        (
            &["sh", "-c", "printf 'out\\n'; printf 'err' >&2; exit 3"],
            Exit::Code(3),
            b"out\n",
            b"err",
        ),
        (&["sh", "-c", "kill -TERM $$"], Exit::Signal(15), b"", b""),
    ];
    for (cmd, exit, stdout, stderr) in rows {
        let r = Local.exec(&request(cmd)).unwrap();
        assert_eq!(r.exit, exit, "{cmd:?}");
        assert_eq!(r.stdout, stdout, "{cmd:?}");
        assert_eq!(r.stderr, stderr, "{cmd:?}");
    }
}

#[test]
fn programs_that_cannot_start() {
    let mut no_workdir = request(&["true"]);
    no_workdir.workdir = Some("/no/such/directory".into());
    let mut file_workdir = request(&["true"]);
    file_workdir.workdir = Some("/bin/sh".into());
    let mut empty_path = request(&["true"]);
    empty_path.env = vec![("PATH".into(), "/no/such/directory".into())];
    let rows = [
        (
            "a name not in PATH",
            request(&["rcl-no-such-program"]),
            Code::PROGRAM_NOT_FOUND,
        ),
        (
            "a path that does not exist",
            request(&["/no/such/program"]),
            Code::PROGRAM_NOT_FOUND,
        ),
        (
            "the PATH of the process",
            empty_path,
            Code::PROGRAM_NOT_FOUND,
        ),
        (
            "a working directory that does not exist",
            no_workdir,
            Code::START_FAILED,
        ),
        (
            "a working directory that is a file",
            file_workdir,
            Code::START_FAILED,
        ),
        (
            "a path that is a directory",
            request(&["/"]),
            Code::START_FAILED,
        ),
    ];
    for (name, req, code) in rows {
        let failure = Local.exec(&req).unwrap_err();
        assert_eq!(failure.code, code, "{name}: {failure}");
        assert_eq!(failure.progress, Progress::NotStarted, "{name}");
    }
}

#[test]
fn the_working_directory_and_the_input() {
    let mut req = request(&["pwd"]);
    req.workdir = Some("/".into());
    assert_eq!(Local.exec(&req).unwrap().stdout, b"/\n");

    let mut req = request(&["cat"]);
    req.stdin = b"some input".to_vec();
    assert_eq!(Local.exec(&req).unwrap().stdout, b"some input");

    // Without input, the process reads the end of the input at once.
    assert_eq!(Local.exec(&request(&["cat"])).unwrap().stdout, b"");
}

#[test]
fn output_that_is_not_utf8_is_kept_as_bytes() {
    let r = Local.exec(&request(&["printf", "a\\377b"])).unwrap();
    assert_eq!(r.stdout, b"a\xffb");
}

#[test]
fn large_outputs_on_both_streams_do_not_block() {
    // More than a pipe holds, on both streams at once.
    let script = "head -c 300000 /dev/zero; head -c 300000 /dev/zero >&2";
    let r = Local.exec(&request(&["sh", "-c", script])).unwrap();
    assert_eq!(r.exit, Exit::Code(0));
    assert_eq!(r.stdout.len(), 300_000);
    assert_eq!(r.stderr.len(), 300_000);
}

#[test]
fn the_process_leads_a_new_group() {
    let script = "ps -o pgid= -p $$; echo $$";
    let r = Local.exec(&request(&["sh", "-c", script])).unwrap();
    let text = String::from_utf8(r.stdout).unwrap();
    let mut lines = text.lines().map(str::trim);
    assert_eq!(lines.next(), lines.next(), "the group id is the process id");
}

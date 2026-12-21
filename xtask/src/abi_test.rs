//! The task `abi-test`: links modules written by hand against a pack in
//! both link modes, as `runcil build` and `runcil run` will, checks that a
//! program holds no symbol of an operation that it does not use, and runs
//! the programs.

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::pack::{self, Target};
use crate::{Result, host_target, llvm_bin, root, run};

/// What the test program must do for each command line: the arguments,
/// the exit status, the standard output, and a text in the standard error.
const CASES: [(&[&str], i32, &str, &str); 8] = [
    (
        &[],
        0,
        "[\"Hello, world one two three\",0,3,true,null,{}]\n",
        "Hello, world\n",
    ),
    (
        &["Ann", "--count=5"],
        0,
        "[\"Hello, Ann one two three\",0,6,true,null,{\"name\":\"Ann\",\"count\":5}]\n",
        "ok      Print Ann",
    ),
    (
        &["--label=env=prod", "--label", "a=x=y"],
        0,
        "[\"Hello, world one two three\",0,3,true,null,{\"label\":{\"a\":\"x=y\",\"env\":\"prod\"}}]\n",
        "Hello, world\n",
    ),
    (
        &["--label=env=prod", "--label=env=prod"],
        2,
        "",
        "--label: the key \"env\" is given twice",
    ),
    (
        &["--count=9223372036854775807"],
        1,
        "",
        "RCL4001 IntegerOverflow at main.rcl:11:17",
    ),
    (
        &["--count=x"],
        2,
        "",
        "--count: \"x\" is not a value of the type int",
    ),
    (
        &["--version"],
        0,
        concat!(
            "abi-test (Runcil runtime ",
            env!("CARGO_PKG_VERSION"),
            ")\n"
        ),
        "",
    ),
    (
        &["--help"],
        0,
        "Usage: abi-test [options] [[--] <name>]\n",
        "",
    ),
];

/// The error of `exec` on macOS for an x86_64 program without Rosetta:
/// `EBADARCH`.
const BAD_ARCH: i32 = 86;

/// Builds the pack of `triple`, compares its `abi.json` with docs/abi.md,
/// links the modules of the test against it in both link modes, and runs
/// the programs if this machine can.
pub fn abi_test(triple: &str) -> Result<()> {
    let target = Target::find(triple)?;
    let pack = pack::build(target)?;
    let read = |name: &str| -> Result<Value> {
        let path = pack.join(name);
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    };
    let manifest = read("pack.json")?;
    crate::abi_doc::update(&read("abi.json")?, true)?;

    let bin = llvm_bin()?;
    let dir = root().join("target/abi-test").join(target.name());
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let sample = assemble(&bin, &pack, &manifest, &dir, "abi")?;
    let lean = assemble(&bin, &pack, &manifest, &dir, "message")?;
    let suite = assemble(&bin, &pack, &manifest, &dir, "suite")?;
    let record = assemble(&bin, &pack, &manifest, &dir, "record")?;

    let mut programs = Vec::new();
    for mode in MODES {
        let program = link(&bin, &pack, &manifest, mode, &sample, &dir)?;
        let lean = link(&bin, &pack, &manifest, mode, &lean, &dir)?;
        let suite = link(&bin, &pack, &manifest, mode, &suite, &dir)?;
        let record = link(&bin, &pack, &manifest, mode, &record, &dir)?;
        // The sample uses `exec`, so a symbol of it shows that the check
        // can see one.
        let used = exec_symbols(&bin, &program)?;
        let mut unused = exec_symbols(&bin, &lean)?;
        unused.extend(exec_symbols(&bin, &suite)?);
        unused.extend(exec_symbols(&bin, &record)?);
        if used.is_empty() {
            return Err(format!(
                "{mode}: {} has no symbol of exec, so the symbol test cannot see one",
                program.display()
            ));
        }
        if !unused.is_empty() {
            return Err(format!(
                "{mode}: a message, test or record program holds symbols of exec {unused:?}"
            ));
        }
        // A shared dispatcher would retain every implementation in a
        // program that calls only a few standard functions.
        for path in [&lean, &suite] {
            let unexpected = symbols_matching(&bin, path, |s| {
                [
                    "rcl_fn_regex_",
                    "rcl_fn_sha256",
                    "rcl_fn_version_",
                    "rcl_value::func::checked::lookup",
                    "rcl_value::func::regex::",
                    "rcl_value::func::encoding::",
                    "rcl_value::func::version::",
                ]
                .iter()
                .any(|name| s.contains(name))
            })?;
            if !unexpected.is_empty() {
                return Err(format!(
                    "{mode}: {} retains unused standard functions {unexpected:?}",
                    path.display()
                ));
            }
        }
        println!("ok   {mode}: linked; only the program that uses exec holds its symbols");
        programs.push((mode, program, lean, suite, record));
    }

    let host = host_target()?;
    if !target.runs_on(Target::find(&host)?) {
        println!("skip this machine ({host}) cannot run a program for {triple}");
        return Ok(());
    }
    let mut outputs = Vec::new();
    for (mode, program, lean, suite, record) in &programs {
        let Some(out) = run_cases(mode, triple, program)? else {
            return Ok(());
        };
        let lean_out = Command::new(lean)
            .arg0("message")
            .output()
            .map_err(|e| format!("{}: {e}", lean.display()))?;
        let lean_err = String::from_utf8_lossy(&lean_out.stderr);
        if !lean_out.status.success() || !lean_err.contains("Hello") {
            return Err(format!(
                "{}: {}, stderr {lean_err:?}",
                lean.display(),
                lean_out.status
            ));
        }
        println!("ok   {mode}: the program without exec runs");
        run_suite(mode, suite)?;
        run_record(mode, record, &dir)?;
        outputs.push(out);
    }
    if outputs.windows(2).any(|w| w[0] != w[1]) {
        return Err("the programs of the two link modes print differently".to_owned());
    }
    println!("ok   the programs of both link modes print the same");
    Ok(())
}

/// The link modes of a pack.
const MODES: [&str; 2] = ["merged", "objects"];

/// Check the type descriptor against real files and the display spelling
/// against help. A missing field differs from an explicit null.
fn run_record(mode: &str, program: &Path, dir: &Path) -> Result<()> {
    let help = Command::new(program)
        .arg("--help")
        .output()
        .map_err(|e| e.to_string())?;
    if !help.status.success()
        || !String::from_utf8_lossy(&help.stdout).contains("--server <app.Server>")
    {
        return Err(format!(
            "{mode}: record help lost the display type: {help:?}"
        ));
    }
    let cases = [
        (
            "default.yaml",
            "server: {hosts: [web, db]}\n",
            Some(serde_json::json!({"hosts": ["web", "db"], "port": 8080})),
        ),
        (
            "explicit.json",
            r#"{"server":{"hosts":[],"port":null,"zone":"eu"}}"#,
            Some(serde_json::json!({"hosts":[],"port":null,"zone":"eu"})),
        ),
        (
            "plain.yaml",
            "server: {hosts: [web, 1.20]}\n",
            Some(serde_json::json!({"hosts": ["web", "1.20"], "port": 8080})),
        ),
        ("invalid.yaml", "server: {hosts: [web, null]}\n", None),
        ("invalid.json", r#"{"server":{"hosts":["web",1]}}"#, None),
    ];
    for (name, data, expected) in cases {
        let path = dir.join(name);
        fs::write(&path, data).map_err(|e| e.to_string())?;
        let out = Command::new(program)
            .arg("--args-file")
            .arg(&path)
            .output()
            .map_err(|e| e.to_string())?;
        let ok = match expected {
            Some(want) => {
                out.status.success()
                    && serde_json::from_slice::<Value>(&out.stdout).ok() == Some(want)
            }
            None => {
                out.status.code() == Some(2)
                    && out.stdout.is_empty()
                    && String::from_utf8_lossy(&out.stderr).contains("/server/hosts/1")
            }
        };
        if !ok {
            return Err(format!("{mode}: binding a record from {name}: {out:?}"));
        }
    }
    println!("ok   {mode}: bind a record from YAML and JSON");
    Ok(())
}

/// A test program has no arguments to bind and no scenario output.
fn run_suite(mode: &str, program: &Path) -> Result<()> {
    for count in 0..=2 {
        let out = Command::new(program)
            .args(&["first", "rest"][..count])
            .output()
            .map_err(|e| format!("{}: {e}", program.display()))?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        let want = if count == 2 {
            concat!(
                "main.rcl:8:1: test \"overflow\" failed\n",
                "lib.rcl:2:19: RCL4001: 9223372036854775807 + 1 is outside the range of int\n",
                "main.rcl:12:1: test \"invalid\" failed\n",
                "lib.rcl:2:19: RCL4006: the text is not a value of type int\n",
                "main.rcl:14:13: called render here\n",
                "main.rcl:16:1: test \"different\" failed\n",
            )
        } else {
            ""
        };
        if out.status.code() != Some(i32::from(count == 2))
            || !out.stdout.is_empty()
            || stderr != want
        {
            return Err(format!(
                "{mode}: test program with {count} arguments: {}, stdout {:?}, stderr {stderr:?}, expected {want:?}",
                out.status,
                String::from_utf8_lossy(&out.stdout)
            ));
        }
    }
    println!("ok   {mode}: empty, passing and failing test programs");
    Ok(())
}

/// Writes the module `crates/rcl-rt-pack/tests/<name>.ll` as a generated one
/// starts, with the triple, the data layout and `abi.ll` of the pack, and
/// assembles it into `<name>.bc` in `dir`.
fn assemble(bin: &Path, pack: &Path, manifest: &Value, dir: &Path, name: &str) -> Result<PathBuf> {
    let text =
        |path: &Path| fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()));
    let module = format!(
        "target datalayout = \"{}\"\ntarget triple = \"{}\"\n\n{}\n{}",
        manifest["datalayout"].as_str().unwrap_or_default(),
        manifest["triple"].as_str().unwrap_or_default(),
        text(&pack.join("abi.ll"))?,
        text(&root().join(format!("crates/rcl-rt-pack/tests/{name}.ll")))?,
    );
    let source = dir.join(format!("{name}.ll"));
    let out = dir.join(format!("{name}.bc"));
    fs::write(&source, module).map_err(|e| format!("{}: {e}", source.display()))?;
    run(Command::new(bin.join("llvm-as"))
        .arg(&source)
        .arg("-o")
        .arg(&out))?;
    Ok(out)
}

/// Links `input` with `rust-lld` and the arguments of `pack.json` for a link
/// mode into `<input name>-<mode>` next to it.
fn link(
    bin: &Path,
    pack: &Path,
    manifest: &Value,
    mode: &str,
    input: &Path,
    dir: &Path,
) -> Result<PathBuf> {
    let stem = input.file_stem().unwrap_or_default().to_string_lossy();
    let program = dir.join(format!("{stem}-{mode}"));
    let link = &manifest["link"];
    let flavor = link["flavor"]
        .as_str()
        .ok_or("pack.json has no link.flavor")?;
    let args: Vec<String> = link[mode]
        .as_array()
        .ok_or_else(|| format!("pack.json has no link.{mode}"))?
        .iter()
        .map(|a| {
            expand(
                a.as_str().unwrap_or_default(),
                &[
                    ("pack", &pack.to_string_lossy()),
                    ("input", &input.to_string_lossy()),
                    ("output", &program.to_string_lossy()),
                ],
            )
        })
        .collect();
    run(Command::new(bin.join("rust-lld"))
        .args(["-flavor", flavor])
        .args(&args))?;
    if cfg!(target_os = "macos") && flavor == "darwin" {
        run(Command::new("codesign")
            .args(["--verify", "--strict"])
            .arg(&program))?;
    }
    Ok(program)
}

/// The symbols of a program that belong to the operation `exec`: its data
/// symbol and the Rust items of `rcl_rt::op::exec`.
fn exec_symbols(bin: &Path, program: &Path) -> Result<Vec<String>> {
    symbols_matching(bin, program, |s| {
        s.contains("rcl_op_exec") || s.contains("rcl_rt::op::exec")
    })
}

fn symbols_matching(
    bin: &Path,
    program: &Path,
    select: impl Fn(&str) -> bool,
) -> Result<Vec<String>> {
    let text = run(Command::new(bin.join("llvm-nm"))
        .arg("--demangle")
        .arg(program))?;
    Ok(text
        .lines()
        .filter(|s| select(s))
        .map(str::to_owned)
        .collect())
}

/// What a program printed for one case: the exit status, the standard
/// output, and the standard error without the time of the run.
type Printed = (Option<i32>, String, String);

/// Runs the program of a link mode with each case. Gives what it printed,
/// or nothing if this machine cannot run it after all.
fn run_cases(mode: &str, triple: &str, program: &Path) -> Result<Option<Vec<Printed>>> {
    let mut failed = Vec::new();
    let mut printed = Vec::new();
    for (args, status, stdout, stderr) in CASES {
        // The program names itself by its first argument as it is.
        let out = match Command::new(program).arg0("abi-test").args(args).output() {
            Ok(out) => out,
            Err(e) if e.raw_os_error() == Some(BAD_ARCH) => {
                println!("skip this machine cannot run a program for {triple}: {e}");
                return Ok(None);
            }
            Err(e) => return Err(format!("{}: {e}", program.display())),
        };
        let got_out = String::from_utf8_lossy(&out.stdout).into_owned();
        let got_err = String::from_utf8_lossy(&out.stderr).into_owned();
        // The help is checked by its first line; every other standard
        // output is compared whole.
        let out_ok = if args == ["--help"] {
            got_out.starts_with(stdout)
        } else {
            got_out == stdout
        };
        let err_ok = if stderr.is_empty() {
            got_err.is_empty()
        } else {
            got_err.contains(stderr)
        };
        let ok = out.status.code() == Some(status) && out_ok && err_ok;
        println!("{} {mode}: {args:?}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failed.push(format!(
                "{mode}: {args:?}: status {:?}, want {status}\nstdout: {got_out:?}\nwant:   {stdout:?}\nstderr: {got_err:?}\nwant a part: {stderr:?}",
                out.status.code()
            ));
        }
        printed.push((out.status.code(), got_out, without_time(&got_err)));
    }
    if failed.is_empty() {
        Ok(Some(printed))
    } else {
        Err(failed.join("\n\n"))
    }
}

/// The text without the time at the end of a summary line, such as
/// `in 0.0s`, which differs between two runs.
fn without_time(text: &str) -> String {
    text.lines()
        .map(|l| match l.rsplit_once(" in ") {
            Some((head, tail)) if tail.ends_with('s') => head,
            _ => l,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Replaces each placeholder `{name}` of `template` by its value, in one pass
/// over the template, so that a value that holds a placeholder, such as a
/// path with `{input}` in it, is inserted as it is. An unknown placeholder
/// stays as it is.
fn expand(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let found = vars.iter().find_map(|(name, value)| {
            let token = format!("{{{name}}}");
            tail.starts_with(&token).then_some((token.len(), *value))
        });
        match found {
            Some((len, value)) => {
                out.push_str(value);
                rest = &tail[len..];
            }
            None => {
                out.push('{');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::expand;

    #[test]
    fn expand_inserts_values_literally() {
        let vars = [
            ("pack", "/tmp/{input}/p"),
            ("input", "/in"),
            ("output", "/out"),
        ];
        assert_eq!(expand("{pack}/rt.bc", &vars), "/tmp/{input}/p/rt.bc");
        assert_eq!(expand("-o{output} {input}", &vars), "-o/out /in");
        assert_eq!(expand("{other} {", &vars), "{other} {");
    }
}

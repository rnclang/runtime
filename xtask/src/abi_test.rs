//! The task `abi-test`: links a module written by hand against a pack, as
//! `runcil build` will, and runs the program.

use std::fs;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

use crate::pack::{self, Function, Target};
use crate::{Result, host_target, llvm_bin, root, run};

/// What the test program must do for each command line: the arguments,
/// the exit status, the standard output, and a text in the standard error.
const CASES: [(&[&str], i32, &str, &str); 5] = [
    (
        &[],
        0,
        "[\"Hello, world\",0,3,true,null]\n",
        "Hello, world\n",
    ),
    (
        &["Ann", "--count=5"],
        0,
        "[\"Hello, Ann\",0,6,true,null]\n",
        "ok      Print Ann",
    ),
    (
        &["--count=9223372036854775807"],
        1,
        "",
        "RCL4001 IntegerOverflow at main.rcl:10:17",
    ),
    (
        &["--count=x"],
        2,
        "",
        "--count: \"x\" is not a value of the type int",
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
/// links the module of the test against it, and runs the program if this
/// machine can.
pub fn abi_test(triple: &str) -> Result<()> {
    let target = Target::find(triple)?;
    let pack = pack::build(target)?;
    let read = |name: &str| -> Result<Value> {
        let path = pack.join(name);
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    };
    let manifest = read("pack.json")?;
    compare(&read("abi.json")?)?;
    println!("ok   abi.json lists the functions of docs/abi.md");

    // The module starts as a generated one does: with the triple and the
    // data layout of the pack and with abi.ll.
    let bin = llvm_bin()?;
    let dir = root().join("target/abi-test").join(target.name());
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let text = |name: &str| fs::read_to_string(name).map_err(|e| format!("{name}: {e}"));
    let module = format!(
        "target datalayout = \"{}\"\ntarget triple = \"{}\"\n\n{}\n{}",
        manifest["datalayout"].as_str().unwrap_or_default(),
        manifest["triple"].as_str().unwrap_or_default(),
        text(&pack.join("abi.ll").to_string_lossy())?,
        text(
            &root()
                .join("crates/rcl-rt-pack/tests/abi.ll")
                .to_string_lossy()
        )?,
    );
    let source = dir.join("abi.ll");
    let input = dir.join("abi.bc");
    let program = dir.join("abi-test");
    fs::write(&source, module).map_err(|e| e.to_string())?;
    run(Command::new(bin.join("llvm-as"))
        .arg(&source)
        .arg("-o")
        .arg(&input))?;

    let link = &manifest["link"];
    let flavor = link["flavor"]
        .as_str()
        .ok_or("pack.json has no link.flavor")?;
    let args: Vec<String> = link["merged"]
        .as_array()
        .ok_or("pack.json has no link.merged")?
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
    println!("ok   linked {}", program.display());
    let host = host_target()?;
    if !target.runs_on(Target::find(&host)?) {
        println!("skip this machine ({host}) cannot run a program for {triple}");
        return Ok(());
    }
    run_cases(triple, &program)
}

/// Compares the functions of `abi.json` with the table "Exported functions"
/// of docs/abi.md: the same names, results and parameters, and no other.
fn compare(abi: &Value) -> Result<()> {
    let empty = Vec::new();
    let got: Vec<String> = abi["functions"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .map(|f| {
            let params: Vec<&str> = f["params"]
                .as_array()
                .unwrap_or(&empty)
                .iter()
                .filter_map(Value::as_str)
                .collect();
            signature(&Function {
                name: f["name"].as_str().unwrap_or_default().to_owned(),
                result: f["result"].as_str().unwrap_or_default().to_owned(),
                params: params.into_iter().map(str::to_owned).collect(),
            })
        })
        .collect();
    let path = root().join("docs/abi.md");
    let doc = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut want = documented(&doc)?;
    want.sort();
    let mut got_sorted = got.clone();
    got_sorted.sort();
    if got_sorted == want {
        return Ok(());
    }
    let missing: Vec<_> = want.iter().filter(|w| !got.contains(w)).collect();
    let extra: Vec<_> = got.iter().filter(|g| !want.contains(g)).collect();
    Err(format!(
        "abi.json and docs/abi.md differ\nonly in docs/abi.md: {missing:#?}\nonly in abi.json: {extra:#?}"
    ))
}

fn signature(f: &Function) -> String {
    format!("{} {}({})", f.result, f.name, f.params.join(", "))
}

/// The functions of the table "Exported functions" of docs/abi.md, such as
/// `i32 rcl_run(i32 argc, ptr argv, ptr program)`, with the parameter names
/// left out.
fn documented(doc: &str) -> Result<Vec<String>> {
    let section = doc
        .split("\n## ")
        .find(|s| s.starts_with("Exported functions"))
        .ok_or("docs/abi.md has no section Exported functions")?;
    let mut out = Vec::new();
    for line in section.lines() {
        let Some(cell) = line.strip_prefix("| `") else {
            continue;
        };
        let text = cell.split('`').next().unwrap_or_default();
        let (head, params) = text
            .split_once('(')
            .ok_or_else(|| format!("docs/abi.md: {text:?} is not a signature"))?;
        let (result, name) = head
            .split_once(' ')
            .ok_or_else(|| format!("docs/abi.md: {text:?} is not a signature"))?;
        let params: Vec<String> = params
            .trim_end_matches(')')
            .split(',')
            .filter_map(|p| p.split_whitespace().next().map(str::to_owned))
            .collect();
        out.push(signature(&Function {
            name: name.to_owned(),
            result: result.to_owned(),
            params,
        }));
    }
    Ok(out)
}

/// Runs the program with each case, if this machine can run it.
fn run_cases(triple: &str, program: &Path) -> Result<()> {
    let mut failed = Vec::new();
    for (args, status, stdout, stderr) in CASES {
        // The program names itself by its first argument as it is.
        let out = match Command::new(program).arg0("abi-test").args(args).output() {
            Ok(out) => out,
            Err(e) if e.raw_os_error() == Some(BAD_ARCH) => {
                println!("skip this machine cannot run a program for {triple}: {e}");
                return Ok(());
            }
            Err(e) => return Err(format!("{}: {e}", program.display())),
        };
        let got_out = String::from_utf8_lossy(&out.stdout);
        let got_err = String::from_utf8_lossy(&out.stderr);
        // The help is checked by its first line; every other standard
        // output is compared whole.
        let out_ok = if args == ["--help"] {
            got_out.starts_with(stdout)
        } else {
            got_out == stdout
        };
        let ok = out.status.code() == Some(status) && out_ok && got_err.contains(stderr);
        println!("{} {args:?}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failed.push(format!(
                "{args:?}: status {:?}, want {status}\nstdout: {got_out:?}\nwant:   {stdout:?}\nstderr: {got_err:?}\nwant a part: {stderr:?}",
                out.status.code()
            ));
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(failed.join("\n\n"))
    }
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

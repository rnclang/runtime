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
    println!("ok   abi.json lists the functions, operations and tables of docs/abi.md");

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

/// Compares `abi.json` with docs/abi.md: the functions of "Exported
/// functions" with their types, the operations of "Symbols of operations"
/// with their arguments and result fields, and the fields of the tables in
/// their order with their marks. Nothing else may be in either.
fn compare(abi: &Value) -> Result<()> {
    let path = root().join("docs/abi.md");
    let doc = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut errors = Vec::new();
    let mut check = |what: &str, mut got: Vec<String>, mut want: Vec<String>, sort: bool| {
        if sort {
            got.sort();
            want.sort();
        }
        if got != want {
            let missing: Vec<_> = want.iter().filter(|w| !got.contains(w)).collect();
            let extra: Vec<_> = got.iter().filter(|g| !want.contains(g)).collect();
            errors.push(format!(
                "the {what} of abi.json and docs/abi.md differ\nonly in docs/abi.md: {missing:#?}\nonly in abi.json: {extra:#?}"
            ));
        }
    };
    check(
        "functions",
        functions(abi),
        documented_functions(&doc)?,
        true,
    );
    check(
        "operations",
        operations(abi)?,
        documented_operations(&doc)?,
        true,
    );
    check("tables", tables(abi), documented_tables(&doc)?, false);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// The strings of a JSON array.
fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn signature(f: &Function) -> String {
    format!("{} {}({})", f.result, f.name, f.params.join(", "))
}

/// The functions of `abi.json`, as `i32 rcl_run(i32, ptr, ptr)`.
fn functions(abi: &Value) -> Vec<String> {
    let empty = Vec::new();
    abi["functions"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .map(|f| {
            signature(&Function {
                name: f["name"].as_str().unwrap_or_default().to_owned(),
                result: f["result"].as_str().unwrap_or_default().to_owned(),
                params: strings(&f["params"]),
            })
        })
        .collect()
}

/// The operations of `abi.json`, as `rcl_op_exec exec (cmd, ...) -> stdout,
/// ...`. The result fields are those after the common fields; the two lists
/// of fields must differ by `output` after the common ones.
fn operations(abi: &Value) -> Result<Vec<String>> {
    let empty = Vec::new();
    let mut out = Vec::new();
    for op in abi["operations"].as_array().unwrap_or(&empty) {
        let symbol = op["symbol"].as_str().unwrap_or_default();
        let plain = strings(&op["result"]);
        let with_output = strings(&op["result_with_output"]);
        let common = with_output
            .iter()
            .position(|f| f == "output")
            .ok_or_else(|| format!("abi.json: {symbol} has no field output"))?;
        let mut expected = plain[..common.min(plain.len())].to_vec();
        expected.push("output".to_owned());
        expected.extend_from_slice(&plain[common.min(plain.len())..]);
        if expected != with_output || common != COMMON_FIELDS.len() {
            return Err(format!(
                "abi.json: the results of {symbol} are not the {} common fields, output and the same fields: {plain:?}, {with_output:?}",
                COMMON_FIELDS.len()
            ));
        }
        if plain[..common] != COMMON_FIELDS {
            return Err(format!(
                "abi.json: the common fields of {symbol} are {:?}, not {COMMON_FIELDS:?}",
                &plain[..common]
            ));
        }
        out.push(operation(
            symbol,
            op["name"].as_str().unwrap_or_default(),
            &strings(&op["args"]),
            &plain[common..],
        ));
    }
    Ok(out)
}

/// The common fields of a result, as docs/abi.md names them.
const COMMON_FIELDS: [&str; 9] = [
    "status",
    "outcome",
    "succeeded",
    "failed",
    "skipped",
    "changed",
    "attempts",
    "duration",
    "error",
];

fn operation(symbol: &str, name: &str, args: &[String], fields: &[String]) -> String {
    format!(
        "{symbol} {name} ({}) -> {}",
        args.join(", "),
        fields.join(", ")
    )
}

/// The fields of the tables of `abi.json` in their order, as
/// `rcl_step 1 op optional`.
fn tables(abi: &Value) -> Vec<String> {
    let empty = Vec::new();
    let mut out = Vec::new();
    for table in abi["tables"].as_array().unwrap_or(&empty) {
        let name = table["name"].as_str().unwrap_or_default();
        for (i, f) in table["fields"]
            .as_array()
            .unwrap_or(&empty)
            .iter()
            .enumerate()
        {
            let mark = if f["optional"] == true {
                "optional"
            } else {
                "required"
            };
            out.push(format!(
                "{name} {i} {} {mark}",
                f["name"].as_str().unwrap_or_default()
            ));
        }
    }
    out
}

/// The section `## <title>` of docs/abi.md.
fn section<'a>(doc: &'a str, title: &str) -> Result<&'a str> {
    doc.split("\n## ")
        .find(|s| s.starts_with(title))
        .ok_or_else(|| format!("docs/abi.md has no section {title}"))
}

/// The cells of a row of a Markdown table, or nothing for another line.
fn cells(line: &str) -> Option<Vec<&str>> {
    let inner = line.strip_prefix('|')?.strip_suffix('|')?;
    Some(inner.split('|').map(str::trim).collect())
}

/// The texts between backticks.
fn ticks(text: &str) -> Vec<String> {
    text.split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// The functions of the table "Exported functions" of docs/abi.md, such as
/// `i32 rcl_run(i32 argc, ptr argv, ptr program)`, with the parameter names
/// left out.
fn documented_functions(doc: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for line in section(doc, "Exported functions")?.lines() {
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

/// The operations of the table of "Symbols of operations" of docs/abi.md,
/// and a check of its sentence about the common fields.
fn documented_operations(doc: &str) -> Result<Vec<String>> {
    let text = section(doc, "Symbols of operations")?;
    let common = text
        .split("\n\n")
        .find(|p| p.contains("common"))
        .map(ticks)
        .unwrap_or_default();
    if common[..common.len().min(COMMON_FIELDS.len())] != COMMON_FIELDS {
        return Err(format!(
            "docs/abi.md: the common fields of a result are not {COMMON_FIELDS:?}: {common:?}"
        ));
    }
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(row) = cells(line) else { continue };
        if !row[0].starts_with("`rcl_op_") {
            continue;
        }
        let [symbol, name, args, fields] = row[..] else {
            return Err(format!("docs/abi.md: {line:?} has not four cells"));
        };
        out.push(operation(
            &ticks(symbol).concat(),
            &ticks(name).concat(),
            &ticks(args),
            &ticks(fields),
        ));
    }
    Ok(out)
}

/// The fields of the tables of the section "Tables" of docs/abi.md: under
/// each heading such as ``### `rcl_step` ``, the rows that start with the
/// number of a word.
fn documented_tables(doc: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for part in section(doc, "Tables")?.split("\n### ").skip(1) {
        let name = ticks(part.lines().next().unwrap_or_default()).concat();
        for line in part.lines() {
            let Some(row) = cells(line) else { continue };
            let Ok(word) = row[0].parse::<usize>() else {
                continue;
            };
            let field = ticks(row.get(1).copied().unwrap_or_default()).concat();
            let mark = match row.get(2).copied().unwrap_or_default() {
                "yes" => "optional",
                "" => "required",
                other => {
                    return Err(format!(
                        "docs/abi.md: {name}.{field} is optional {other:?}, not yes or empty"
                    ));
                }
            };
            out.push(format!("{name} {word} {field} {mark}"));
        }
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

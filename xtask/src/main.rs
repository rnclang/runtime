//! Tasks of the repository that need more than `cargo`.
//!
//! Run them with `cargo xtask <task>`. The tasks that build packs arrive with
//! rnclang/runtime#10.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const USAGE: &str = "usage: cargo xtask <task>

Tasks:
  abi-test             Link crates/rcl-rt-pack/tests/abi.ll with the bitcode of
                       the runtime for this machine, run the program, and check
                       what it does
  spec                 Fetch the files of the specification that spec.lock pins
                       into rnclang/, if they are not there, and print the
                       directory
  spec update <name>   Pin a tag, a branch or a full commit id of the
                       specification: write spec.lock and fill rnclang/
  spec check           Build the lock again from the archive of the pinned
                       commit and fail if it differs from spec.lock
  help                 Print this text
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        None | Some("help" | "--help" | "-h") => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some("abi-test") => abi_test(),
        Some("spec") => spec(&args[1..]),
        Some(task) => {
            eprintln!("xtask: unknown task {task:?}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::FAILURE
        }
    }
}

type Result<T> = std::result::Result<T, String>;

fn spec(args: &[String]) -> Result<()> {
    let root = root();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        [] => {
            let dir = rcl_spec::ensure(&root).map_err(|e| e.to_string())?;
            println!("{}", dir.display());
            Ok(())
        }
        ["update", name] => rcl_spec::update(&root, name).map_err(|e| e.to_string()),
        ["check"] => rcl_spec::check(&root).map_err(|e| e.to_string()),
        _ => Err(format!("unknown arguments of spec: {args:?}\n\n{USAGE}")),
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask is in the workspace")
        .to_path_buf()
}

/// Runs a command and gives its standard output. A failure is an error with
/// the standard error of the command.
fn run(cmd: &mut Command) -> Result<String> {
    let out = cmd
        .output()
        .map_err(|e| format!("{cmd:?} cannot be started: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{cmd:?} failed with {}:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn rustc_value(key: &str) -> Result<String> {
    let text = run(Command::new("rustc").arg("-vV"))?;
    text.lines()
        .find_map(|l| l.strip_prefix(key).map(|v| v.trim().to_owned()))
        .ok_or_else(|| format!("rustc -vV has no {key}"))
}

/// The directory of the LLVM tools of the toolchain: the component
/// `llvm-tools` of rust-toolchain.toml.
fn llvm_bin(host: &str) -> Result<PathBuf> {
    let sysroot = run(Command::new("rustc").args(["--print", "sysroot"]))?;
    let bin = Path::new(sysroot.trim())
        .join("lib/rustlib")
        .join(host)
        .join("bin");
    if !bin.join("llvm-link").exists() {
        return Err(format!(
            "{} has no llvm-link: add the component llvm-tools",
            bin.display()
        ));
    }
    Ok(bin)
}

/// Builds the bitcode of the runtime for `target` with the profile `pack`,
/// and gives its path.
fn bitcode(target: &str) -> Result<PathBuf> {
    let root = root();
    run(Command::new(env!("CARGO"))
        .current_dir(&root)
        .args([
            "rustc",
            "--quiet",
            "--package",
            "rcl-rt-pack",
            "--profile",
            "pack",
        ])
        .args(["--crate-type", "staticlib", "--target", target])
        .args(["--", "--emit=llvm-bc"]))?;
    // The place of the file depends on the layout of the build directory
    // of cargo, so the task searches the directory of the profile.
    let deps = root.join("target").join(target).join("pack");
    let mut found = Vec::new();
    find(&deps, &mut found);
    let newest = found
        .into_iter()
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            name.starts_with("rcl_rt_pack-") && name.ends_with(".bc") && !name.contains("rcgu")
        })
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok());
    newest.ok_or_else(|| format!("no bitcode of rcl_rt_pack in {}", deps.display()))
}

fn find(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            find(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// The lines `target datalayout` and `target triple` of a bitcode file.
fn target_lines(bin: &Path, bc: &Path) -> Result<String> {
    let text = run(Command::new(bin.join("llvm-dis")).arg(bc).args(["-o", "-"]))?;
    Ok(text
        .lines()
        .filter(|l| l.starts_with("target datalayout") || l.starts_with("target triple"))
        .map(|l| format!("{l}\n"))
        .collect())
}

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

fn abi_test() -> Result<()> {
    let host = rustc_value("host:")?;
    let bin = llvm_bin(&host)?;
    let bc = bitcode(&host)?;
    let dir = root().join("target/abi-test");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let source = std::fs::read_to_string(root().join("crates/rcl-rt-pack/tests/abi.ll"))
        .map_err(|e| e.to_string())?;
    let module = dir.join("abi.ll");
    std::fs::write(&module, target_lines(&bin, &bc)? + &source).map_err(|e| e.to_string())?;

    let linked = dir.join("abi.bc");
    let object = dir.join("abi.o");
    let program = dir.join("abi-test");
    run(Command::new(bin.join("llvm-link"))
        .arg(&module)
        .arg(&bc)
        .arg("-o")
        .arg(&linked))?;
    run(Command::new(bin.join("llc"))
        .args(["-O2", "-filetype=obj", "-relocation-model=pic"])
        .arg(&linked)
        .arg("-o")
        .arg(&object))?;
    let mut link = Command::new("cc");
    link.arg(&object).arg("-o").arg(&program);
    if host.contains("linux") {
        link.args(["-lpthread", "-ldl", "-lm"]);
    }
    run(&mut link)?;

    let mut failed = Vec::new();
    for (args, status, stdout, stderr) in CASES {
        // The program names itself by its first argument as it is.
        let out = Command::new(&program)
            .arg0("abi-test")
            .args(args)
            .output()
            .map_err(|e| e.to_string())?;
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

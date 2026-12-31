//! Tasks of the repository that need more than `cargo`.
//!
//! Run them with `cargo xtask <task>`.

mod abi_doc;
mod abi_test;
mod describe;
mod pack;
mod world;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use sha2::{Digest, Sha256};

use crate::pack::Variant;

const USAGE: &str = "usage: cargo xtask <task>

Tasks:
  pack --target <triple> [--variant test | --tag <tag>]
                             Build the pack of a target in target/packs/:
                             the directory <os>-<arch>/ and the archive
                             pack-<os>-<arch>.tar.zst. The targets are
                             x86_64-unknown-linux-musl,
                             aarch64-unknown-linux-musl,
                             aarch64-apple-darwin and x86_64-apple-darwin.
                             The variant test, <os>-<arch>-test/, adds the
                             scripted host of the conformance harness. With
                             --tag, the pack is for the release of that tag,
                             which is v and the version in Cargo.toml
  abi-doc [--check]          Build a host pack and update the ABI contract in
                             docs/abi-reference.md. With --check, fail on
                             drift without changing the page
  abi-test [--target <triple>] [--variant test]
                             Build the pack of a target, the one of this
                             machine by default, link the modules of
                             crates/rcl-rt-pack/tests against it with the
                             linker of the Rust release, and run the
                             programs if this machine can. The variant test
                             also runs the run cases of the scripted host
  spec                       Fetch the files of the specification that
                             spec.lock pins into rnclang/, if they are not
                             there, and print the directory
  spec update <name>         Pin a tag, a branch or a full commit id of the
                             specification: write spec.lock and fill rnclang/
  spec check                 Build the lock again from the archive of the
                             pinned commit and fail if it differs from
                             spec.lock
  help                       Print this text
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        [] | ["help" | "--help" | "-h"] => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        ["pack", "--target", target] => pack::pack(target, Variant::Normal),
        ["pack", "--target", target, "--variant", variant] => {
            Variant::find(variant).and_then(|v| pack::pack(target, v))
        }
        ["pack", "--target", target, "--tag", tag] => {
            pack::check_tag(tag).and_then(|()| pack::pack(target, Variant::Normal))
        }
        ["abi-doc"] => abi_doc::generate(false),
        ["abi-doc", "--check"] => abi_doc::generate(true),
        ["abi-test"] => host_target().and_then(|t| abi_test::abi_test(&t, Variant::Normal)),
        ["abi-test", "--variant", variant] => Variant::find(variant)
            .and_then(|v| host_target().and_then(|t| abi_test::abi_test(&t, v))),
        ["abi-test", "--target", target] => abi_test::abi_test(target, Variant::Normal),
        ["abi-test", "--target", target, "--variant", variant] => {
            Variant::find(variant).and_then(|v| abi_test::abi_test(target, v))
        }
        ["spec", rest @ ..] => spec(rest),
        _ => {
            eprintln!("xtask: unknown arguments {args:?}\n\n{USAGE}");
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

fn spec(args: &[&str]) -> Result<()> {
    let root = root();
    match args {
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

fn sysroot() -> Result<PathBuf> {
    let text = run(Command::new("rustc").args(["--print", "sysroot"]))?;
    Ok(PathBuf::from(text.trim()))
}

/// The directory of the LLVM tools and of `rust-lld` of the toolchain: the
/// component `llvm-tools` of rust-toolchain.toml.
fn llvm_bin() -> Result<PathBuf> {
    let host = rustc_value("host:")?;
    let bin = sysroot()?.join("lib/rustlib").join(host).join("bin");
    if !bin.join("llvm-dis").exists() {
        return Err(format!(
            "{} has no llvm-dis: add the component llvm-tools",
            bin.display()
        ));
    }
    Ok(bin)
}

/// The pack target of this machine: the musl target of the same processor
/// on Linux.
fn host_target() -> Result<String> {
    let host = rustc_value("host:")?;
    let arch = host.split('-').next().unwrap_or_default();
    if host.contains("-apple-darwin") {
        Ok(host)
    } else if host.contains("-linux-") {
        Ok(format!("{arch}-unknown-linux-musl"))
    } else {
        Err(format!("no pack target for the machine {host}"))
    }
}

/// The SHA-256 of a file in lowercase hexadecimal.
fn sha256(path: &Path) -> Result<String> {
    let data = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

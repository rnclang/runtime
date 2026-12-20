//! The task `pack`: the prepared runtime of one target (design/architecture.md,
//! section 7.1). docs/pack.md describes what a pack holds.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::{Result, describe, llvm_bin, root, run, rustc_value, sha256, sysroot};

/// A target that has a pack, and the name of its pack.
pub struct Target {
    /// The target of Rust, such as `x86_64-unknown-linux-musl`.
    pub triple: &'static str,
    os: &'static str,
    arch: &'static str,
}

const TARGETS: [Target; 4] = [
    Target {
        triple: "x86_64-unknown-linux-musl",
        os: "linux",
        arch: "amd64",
    },
    Target {
        triple: "aarch64-unknown-linux-musl",
        os: "linux",
        arch: "arm64",
    },
    Target {
        triple: "aarch64-apple-darwin",
        os: "darwin",
        arch: "arm64",
    },
    Target {
        triple: "x86_64-apple-darwin",
        os: "darwin",
        arch: "amd64",
    },
];

/// The start files and libraries that a pack for Linux takes from
/// `self-contained` of the Rust release.
const MUSL_FILES: [&str; 5] = ["crt1.o", "crti.o", "crtn.o", "libc.a", "libunwind.a"];

/// The notice of the musl release in `libc.a` of the Rust release. The Rust
/// distribution does not carry it.
const MUSL_COPYRIGHT: &str = "xtask/licenses/musl-1.2.5-COPYRIGHT";

impl Target {
    /// The target of a Rust target triple, or an error that lists them.
    pub fn find(triple: &str) -> Result<&'static Target> {
        TARGETS.iter().find(|t| t.triple == triple).ok_or_else(|| {
            let all: Vec<_> = TARGETS.iter().map(|t| t.triple).collect();
            format!("no pack for {triple}; the targets are {}", all.join(", "))
        })
    }

    /// `<os>-<arch>`, such as `linux-amd64`.
    pub fn name(&self) -> String {
        format!("{}-{}", self.os, self.arch)
    }

    fn darwin(&self) -> bool {
        self.os == "darwin"
    }

    /// Whether a program for this target may run on the machine of `host`:
    /// the same system and processor, or an x86_64 program on an arm64 Mac,
    /// which runs it with Rosetta if it is installed. An Intel Mac cannot
    /// run an arm64 program.
    pub fn runs_on(&self, host: &Target) -> bool {
        self.os == host.os
            && (self.arch == host.arch
                || (self.darwin() && self.arch == "amd64" && host.arch == "arm64"))
    }
}

/// The task `pack`: builds the directory and the archive of the pack of a
/// target and prints the size of every part.
pub fn pack(triple: &str) -> Result<()> {
    let target = Target::find(triple)?;
    let dir = build(target)?;
    let archive = archive(target, &dir)?;
    println!("pack {} in {}", target.name(), dir.display());
    for (path, size) in sizes(&dir)? {
        println!("{size:>12}  {path}");
    }
    let size = fs::metadata(&archive).map_err(|e| e.to_string())?.len();
    println!("{size:>12}  {}", archive.display());
    Ok(())
}

/// Builds the directory of the pack of `target`, `target/packs/<os>-<arch>/`,
/// and gives its path.
pub fn build(target: &Target) -> Result<PathBuf> {
    if std::env::var_os("RUNCIL_SPEC_DIR").is_some_and(|v| !v.is_empty()) {
        return Err("RUNCIL_SPEC_DIR is set: a pack records the commit of spec.lock and the contract files of that commit, so it is built from the pinned files only".to_owned());
    }
    let root = root();
    let spec = rcl_spec::ensure(&root).map_err(|e| e.to_string())?;
    let lock = rcl_spec::Lock::read(&root).map_err(|e| e.to_string())?;
    let bin = llvm_bin()?;
    let rt = compile(target)?;

    let dir = root.join("target/packs").join(target.name());
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    copy(&rt.bitcode, &dir.join("rt.bc"))?;
    copy(&rt.objects, &dir.join("rt.a"))?;
    let lib = sysroot()?
        .join("lib/rustlib")
        .join(target.triple)
        .join("lib");
    copy(&builtins(&lib)?, &dir.join("libcompiler_builtins.a"))?;
    if !target.darwin() {
        for name in MUSL_FILES {
            copy(&lib.join("self-contained").join(name), &dir.join(name))?;
        }
    }

    let ir = run(Command::new(bin.join("llvm-dis"))
        .arg(dir.join("rt.bc"))
        .args(["-o", "-"]))?;
    let module = Module::read(&ir)?;
    let abi = module.abi()?;
    module.check_operations()?;
    write(&dir.join("abi.ll"), &module.declarations(abi))?;
    write(&dir.join("abi.json"), &json_text(&module.abi_json(abi)))?;
    if target.darwin() {
        let work = rt.bitcode.with_file_name("whole.dylib");
        write(
            &dir.join("libSystem.tbd"),
            &tbd(&bin, &module, &dir, &work)?,
        )?;
    }
    licenses(target, &root, &dir)?;

    let pack = json!({
        "target": target.triple,
        "triple": module.triple,
        "datalayout": module.datalayout,
        "abi": abi,
        "rust": rustc_value("release:")?,
        "llvm": rustc_value("LLVM version:")?,
        "spec": {
            "commit": lock.commit,
            "contracts": contracts(&spec)?,
        },
        "link": link(target, &module)?,
        "files": digests(&dir)?,
    });
    write(&dir.join("pack.json"), &json_text(&pack))?;
    Ok(dir)
}

/// The runtime of a target from one compilation: as bitcode, and as a
/// static library of native objects.
struct Runtime {
    bitcode: PathBuf,
    objects: PathBuf,
}

/// Builds the runtime for `target` with the profile `pack` and gives the
/// paths of its two forms. The task names the files, because their place in
/// the target directory of cargo changes between Rust releases.
fn compile(target: &Target) -> Result<Runtime> {
    let root = root();
    let dir = root.join("target/packs/build").join(target.triple);
    let rt = Runtime {
        bitcode: dir.join("rt.bc"),
        objects: dir.join("rt.a"),
    };
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !rt.bitcode.exists() || !rt.objects.exists() {
        // Cargo does not know the file that `--emit` names. A build that
        // cargo finds fresh would not write it again.
        run(Command::new(env!("CARGO")).current_dir(&root).args([
            "clean",
            "--quiet",
            "--package",
            "rcl-rt-pack",
            "--profile",
            "pack",
            "--target",
            target.triple,
        ]))?;
    }
    let mut emit = std::ffi::OsString::from("--emit=llvm-bc=");
    emit.push(&rt.bitcode);
    emit.push(",link=");
    emit.push(&rt.objects);
    run(Command::new(env!("CARGO"))
        .current_dir(&root)
        .args(["rustc", "--quiet", "--package", "rcl-rt-pack"])
        .args(["--profile", "pack", "--crate-type", "staticlib"])
        .args(["--target", target.triple, "--"])
        .arg(emit))?;
    for path in [&rt.bitcode, &rt.objects] {
        if !path.exists() {
            return Err(format!("cargo rustc wrote no {}", path.display()));
        }
    }
    Ok(rt)
}

/// `libcompiler_builtins-<hash>.rlib` of the Rust release for a target.
fn builtins(lib: &Path) -> Result<PathBuf> {
    let entries = fs::read_dir(lib).map_err(|e| format!("{}: {e}", lib.display()))?;
    let found: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            name.starts_with("libcompiler_builtins-") && name.ends_with(".rlib")
        })
        .collect();
    match found.as_slice() {
        [one] => Ok(one.clone()),
        _ => Err(format!(
            "{} has {} files libcompiler_builtins-*.rlib, not one",
            lib.display(),
            found.len()
        )),
    }
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    fs::copy(from, to)
        .map(drop)
        .map_err(|e| format!("{} to {}: {e}", from.display(), to.display()))
}

fn write(path: &Path, text: &str) -> Result<()> {
    fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

fn json_text(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("a JSON value is written");
    text.push('\n');
    text
}

/// A function of the runtime: a defined function whose name starts with
/// `rcl_`, with the types of its result and its parameters.
pub struct Function {
    /// The name, such as `rcl_run`.
    pub name: String,
    /// The type of the result in LLVM, such as `i32` or `void`.
    pub result: String,
    /// The types of the parameters in LLVM.
    pub params: Vec<String>,
}

/// A data symbol of the runtime, such as `rcl_op_exec`, with its type in
/// the bitcode.
struct Data {
    name: String,
    /// `constant` or `global`.
    keyword: String,
    ty: String,
}

/// What the task reads from the text of `rt.bc`.
struct Module {
    triple: String,
    datalayout: String,
    functions: Vec<Function>,
    data: Vec<Data>,
}

/// The types that the C interface allows (docs/abi.md).
const PARAM_TYPES: [&str; 4] = ["ptr", "i32", "i64", "double"];
const RESULT_TYPES: [&str; 5] = ["void", "ptr", "i32", "i64", "double"];

impl Module {
    fn read(ir: &str) -> Result<Module> {
        let quoted = |key: &str| {
            ir.lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|v| v.strip_prefix(" = \""))
                .and_then(|v| v.strip_suffix('"'))
                .map(str::to_owned)
                .ok_or_else(|| format!("the bitcode has no line {key}"))
        };
        let mut functions = Vec::new();
        let mut data = Vec::new();
        for line in ir.lines() {
            if let Some(f) = function(line)? {
                functions.push(f);
            }
            if let Some(d) = data_symbol(line)? {
                data.push(d);
            }
        }
        functions.sort_by(|a, b| a.name.cmp(&b.name));
        data.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Module {
            triple: quoted("target triple")?,
            datalayout: quoted("target datalayout")?,
            functions,
            data,
        })
    }

    /// Fails unless the data symbols of the bitcode are the symbols of the
    /// operations that `abi.json` lists.
    fn check_operations(&self) -> Result<()> {
        let mut want: Vec<&str> = rcl_rt::abi::operations()
            .iter()
            .map(|(symbol, _)| *symbol)
            .collect();
        want.sort_unstable();
        let got: Vec<&str> = self.data.iter().map(|d| d.name.as_str()).collect();
        if got == want {
            Ok(())
        } else {
            Err(format!(
                "the bitcode defines the operations {got:?}, and rcl_rt::abi::operations() lists {want:?}"
            ))
        }
    }

    /// The number of the interface, from the function `rcl_abi_N`.
    fn abi(&self) -> Result<u32> {
        let numbers: Vec<u32> = self
            .functions
            .iter()
            .filter_map(|f| f.name.strip_prefix("rcl_abi_")?.parse().ok())
            .collect();
        match numbers.as_slice() {
            [n] => Ok(*n),
            _ => Err(format!(
                "the bitcode defines {} functions rcl_abi_N, not one",
                numbers.len()
            )),
        }
    }

    /// The text of `abi.ll`.
    fn declarations(&self, abi: u32) -> String {
        let mut text = format!(
            "; The functions and the operations of the runtime, interface {abi}. Written by\n; `cargo xtask pack` from rt.bc.\n"
        );
        for f in &self.functions {
            text += &format!(
                "declare {} @{}({})\n",
                f.result,
                f.name,
                f.params.join(", ")
            );
        }
        for d in &self.data {
            text += &format!("@{} = external {} {}\n", d.name, d.keyword, d.ty);
        }
        text
    }

    /// The content of `abi.json`.
    fn abi_json(&self, abi: u32) -> Value {
        let functions: Vec<Value> = self
            .functions
            .iter()
            .map(|f| json!({"name": f.name, "result": f.result, "params": f.params}))
            .collect();
        json!({
            "abi": abi,
            "functions": functions,
            "tables": describe::tables(&rcl_rt::abi::tables::TABLES),
            "kinds": describe::kinds(&rcl_rt::abi::tables::KINDS),
            "operations": describe::operations(&rcl_rt::abi::operations()),
        })
    }
}

/// The function of a line `define ... @rcl_...(...)` of IR text, if the line
/// is one with external linkage.
fn function(line: &str) -> Result<Option<Function>> {
    let Some(rest) = line.strip_prefix("define ") else {
        return Ok(None);
    };
    let Some(at) = rest.find("@rcl_") else {
        return Ok(None);
    };
    // The parts before the name: linkage, attributes and the result type.
    // An attribute such as `range(i32 0, 2)` holds a type in parentheses.
    let head = without_parens(&rest[..at]);
    let words: Vec<&str> = head.split_whitespace().collect();
    if words.iter().any(|w| matches!(*w, "internal" | "private")) {
        return Ok(None);
    }
    let after = &rest[at + 1..];
    let open = after
        .find('(')
        .ok_or_else(|| format!("no parameters in {line:?}"))?;
    let name = after[..open].to_owned();
    let result = words
        .iter()
        .rev()
        .find(|w| RESULT_TYPES.contains(w))
        .ok_or_else(|| format!("{name}: the result type is not one of {RESULT_TYPES:?}"))?;
    let mut params = Vec::new();
    for part in split_params(&after[open + 1..]) {
        let part = without_parens(part);
        let ty = part.split_whitespace().next().unwrap_or_default();
        if !PARAM_TYPES.contains(&ty) {
            return Err(format!(
                "{name}: a parameter of the type {ty:?}; the interface allows {PARAM_TYPES:?}"
            ));
        }
        params.push(ty.to_owned());
    }
    Ok(Some(Function {
        name,
        result: (*result).to_owned(),
        params,
    }))
}

/// The data symbol of a line `@rcl_op_... = ... constant <type> ...` of IR
/// text, if the line defines one.
fn data_symbol(line: &str) -> Result<Option<Data>> {
    let Some(rest) = line.strip_prefix("@rcl_op_") else {
        return Ok(None);
    };
    let (name, rest) = rest
        .split_once(" = ")
        .ok_or_else(|| format!("no definition in {line:?}"))?;
    let mut words = rest.split(' ');
    let keyword = words
        .find(|w| matches!(*w, "constant" | "global"))
        .ok_or_else(|| format!("rcl_op_{name} is neither a constant nor a global"))?;
    let after = &rest[rest.find(&format!(" {keyword} ")).unwrap_or(0) + keyword.len() + 2..];
    // The type ends at the first space outside brackets: `<{ ptr, ptr }>`.
    let mut depth = 0usize;
    let mut end = after.len();
    for (i, c) in after.char_indices() {
        match c {
            '<' | '{' | '[' | '(' => depth += 1,
            '>' | '}' | ']' | ')' => depth = depth.saturating_sub(1),
            ' ' if depth == 0 => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    Ok(Some(Data {
        name: format!("rcl_op_{name}"),
        keyword: keyword.to_owned(),
        ty: after[..end].to_owned(),
    }))
}

/// The text without the parts in parentheses.
fn without_parens(text: &str) -> String {
    let mut depth = 0usize;
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// The parameters of a parameter list that starts after its `(`: the parts
/// between commas outside parentheses, up to the closing `)`.
fn split_params(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (i, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => {
                parts.push(&text[start..i]);
                break;
            }
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.retain(|p| !p.trim().is_empty());
    parts
}

/// The processor and the system version of a darwin triple of LLVM, such as
/// `arm64` and `11.0.0` of `arm64-apple-macosx11.0.0`.
fn darwin(triple: &str) -> Result<(&str, &str)> {
    let (arch, rest) = triple
        .split_once('-')
        .ok_or_else(|| format!("{triple} is not a darwin triple"))?;
    let version = rest
        .strip_prefix("apple-macosx")
        .ok_or_else(|| format!("{triple} is not a darwin triple"))?;
    Ok((arch, version))
}

/// The stub `libSystem.tbd`, TBD version 4, with the symbols that a link of
/// the whole runtime takes from the system. The list is made at every build:
/// the standard library of each Rust release imports other names.
fn tbd(bin: &Path, module: &Module, dir: &Path, work: &Path) -> Result<String> {
    let (arch, version) = darwin(&module.triple)?;
    // A library keeps every function of the runtime, and the system symbols
    // stay undefined.
    run(Command::new(bin.join("rust-lld"))
        .args(["-flavor", "darwin", "-arch", arch])
        .args(["-platform_version", "macos", version, version])
        .args(["-dylib", "-undefined", "dynamic_lookup"])
        .arg(dir.join("rt.bc"))
        .arg(dir.join("libcompiler_builtins.a"))
        .arg("-o")
        .arg(work))?;
    let names = run(Command::new(bin.join("llvm-nm"))
        .args(["--undefined-only", "--format=just-symbols"])
        .arg(work))?;
    let mut symbols: BTreeSet<&str> = names.lines().filter(|l| !l.is_empty()).collect();
    // The program refers to it for lazy binding; the library does not.
    symbols.insert("dyld_stub_binder");
    let list: Vec<String> = symbols.iter().map(|s| format!("'{s}'")).collect();
    let target = format!("{arch}-macos");
    Ok(format!(
        "--- !tapi-tbd\ntbd-version:     4\ntargets:         [ {target} ]\ninstall-name:    '/usr/lib/libSystem.B.dylib'\ncurrent-version: 1\nexports:\n  - targets:         [ {target} ]\n    symbols:         [ {} ]\n...\n",
        list.join(", ")
    ))
}

/// The arguments of `rust-lld` for each link mode: `merged` with `rt.bc`,
/// which the link optimizes together with the scenario, and `objects` with
/// `rt.a`. `{pack}` stands for the directory of the pack, `{input}` for the
/// bitcode of the scenario and `{output}` for the program.
fn link(target: &Target, module: &Module) -> Result<Value> {
    let darwin = if target.darwin() {
        Some(darwin(&module.triple)?)
    } else {
        None
    };
    // The runtime defines `rust_eh_personality`, and objects of
    // `libcompiler_builtins` that the link pulls in late refer to it. `-u`
    // keeps it through link-time optimization.
    #[rustfmt::skip]
    let args = |runtime: &str| -> Vec<String> {
        let list = match darwin {
            Some((arch, version)) => vec![
                "-arch", arch,
                "-platform_version", "macos", version, version,
                "-dead_strip",
                "--lto-O1",
                "-u", "_rust_eh_personality",
                "{input}",
                runtime,
                "{pack}/libcompiler_builtins.a",
                "{pack}/libSystem.tbd",
                "-o", "{output}",
            ],
            None => vec![
                "-static",
                "--gc-sections",
                "--eh-frame-hdr",
                "-z", "noexecstack",
                "--lto-O1",
                "-u", "rust_eh_personality",
                "{pack}/crt1.o",
                "{pack}/crti.o",
                "{input}",
                runtime,
                "{pack}/libunwind.a",
                "{pack}/libc.a",
                "{pack}/libcompiler_builtins.a",
                "{pack}/crtn.o",
                "-o", "{output}",
            ],
        };
        list.into_iter().map(str::to_owned).collect()
    };
    Ok(json!({
        "flavor": if darwin.is_some() { "darwin" } else { "gnu" },
        "merged": args("{pack}/rt.bc"),
        "objects": args("{pack}/rt.a"),
    }))
}

/// The files of a directory with their sizes, by their paths from it.
fn sizes(dir: &Path) -> Result<BTreeMap<String, u64>> {
    let mut out = BTreeMap::new();
    for path in files(dir)? {
        let size = fs::metadata(dir.join(&path))
            .map_err(|e| format!("{path}: {e}"))?
            .len();
        out.insert(path, size);
    }
    Ok(out)
}

/// The SHA-256 of every file of the pack but `pack.json`.
fn digests(dir: &Path) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for path in files(dir)? {
        if path != "pack.json" {
            out.insert(path.clone(), sha256(&dir.join(&path))?);
        }
    }
    Ok(out)
}

/// The SHA-256 of every contract file, by its path in the specification.
fn contracts(spec: &Path) -> Result<BTreeMap<String, String>> {
    let dir = spec.join("spec/contracts");
    let mut out = BTreeMap::new();
    if !dir.exists() {
        return Ok(out);
    }
    for path in files(&dir)? {
        out.insert(format!("spec/contracts/{path}"), sha256(&dir.join(&path))?);
    }
    Ok(out)
}

/// The paths of the files under `dir`, with `/` between the parts, sorted.
fn files(dir: &Path) -> Result<Vec<String>> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<()> {
        let entries = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
                walk(&entry.path(), &rel, out)?;
            } else {
                out.push(rel);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out)?;
    out.sort();
    Ok(out)
}

/// Copies the license texts into `licenses/` of the pack: the license of
/// this repository, the notices of the Rust standard library with their
/// license texts, the notice of musl for Linux, and the license files of
/// every crate that the runtime links.
fn licenses(target: &Target, root: &Path, dir: &Path) -> Result<()> {
    let out = dir.join("licenses");
    copy(&root.join("LICENSE"), &out.join("LICENSE"))?;
    let doc = sysroot()?.join("share/doc/rust");
    copy(
        &doc.join("COPYRIGHT-library.html"),
        &out.join("rust/COPYRIGHT-library.html"),
    )?;
    for name in files(&doc.join("licenses"))? {
        copy(
            &doc.join("licenses").join(&name),
            &out.join("rust/licenses").join(&name),
        )?;
    }
    if !target.darwin() {
        copy(&root.join(MUSL_COPYRIGHT), &out.join("musl/COPYRIGHT"))?;
    }
    for (name, dir) in crates(target)? {
        let mut found = false;
        let entries = fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().to_uppercase();
            let notice = [
                "LICENSE",
                "LICENCE",
                "COPYING",
                "COPYRIGHT",
                "NOTICE",
                "UNLICENSE",
            ]
            .iter()
            .any(|p| file.starts_with(p));
            if notice && entry.path().is_file() {
                copy(
                    &entry.path(),
                    &out.join("crates").join(&name).join(entry.file_name()),
                )?;
                found = true;
            }
        }
        if !found {
            return Err(format!(
                "the crate {name} in {} has no license file",
                dir.display()
            ));
        }
    }
    Ok(())
}

/// The crates that the runtime links for a target, as `<name>-<version>`
/// with their directories: the normal dependencies of `rcl-rt-pack`, without
/// the crates of this workspace and without procedural macros, which run in
/// the compiler.
fn crates(target: &Target) -> Result<BTreeMap<String, PathBuf>> {
    let text = run(Command::new(env!("CARGO"))
        .current_dir(root())
        .args(["metadata", "--format-version", "1", "--filter-platform"])
        .arg(target.triple))?;
    let meta: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let empty = Vec::new();
    let packages = meta["packages"].as_array().unwrap_or(&empty);
    let by_id: BTreeMap<&str, &Value> = packages
        .iter()
        .filter_map(|p| Some((p["id"].as_str()?, p)))
        .collect();
    let nodes: BTreeMap<&str, &Value> = meta["resolve"]["nodes"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .filter_map(|n| Some((n["id"].as_str()?, n)))
        .collect();
    let start = packages
        .iter()
        .find(|p| p["name"] == "rcl-rt-pack")
        .and_then(|p| p["id"].as_str())
        .ok_or("cargo metadata has no rcl-rt-pack")?;

    let mut out = BTreeMap::new();
    let mut seen = BTreeSet::from([start]);
    let mut todo = vec![start];
    while let Some(id) = todo.pop() {
        let deps = nodes
            .get(id)
            .and_then(|n| n["deps"].as_array())
            .unwrap_or(&empty);
        for dep in deps {
            let normal = dep["dep_kinds"]
                .as_array()
                .unwrap_or(&empty)
                .iter()
                .any(|k| k["kind"].is_null());
            let Some(pkg) = dep["pkg"].as_str() else {
                continue;
            };
            let Some(package) = by_id.get(pkg) else {
                continue;
            };
            let proc_macro = package["targets"]
                .as_array()
                .unwrap_or(&empty)
                .iter()
                .any(|t| {
                    t["kind"]
                        .as_array()
                        .is_some_and(|k| k.iter().any(|k| k == "proc-macro"))
                });
            if !normal || proc_macro || !seen.insert(pkg) {
                continue;
            }
            todo.push(pkg);
            if package["source"].is_null() {
                continue;
            }
            let name = format!(
                "{}-{}",
                package["name"].as_str().unwrap_or_default(),
                package["version"].as_str().unwrap_or_default()
            );
            let manifest = PathBuf::from(package["manifest_path"].as_str().unwrap_or_default());
            let dir = manifest.parent().map(Path::to_path_buf).unwrap_or_default();
            out.insert(name, dir);
        }
    }
    Ok(out)
}

/// Packs the directory into `target/packs/pack-<os>-<arch>.tar.zst`.
fn archive(target: &Target, dir: &Path) -> Result<PathBuf> {
    let base = dir.parent().unwrap_or(dir);
    let tar = base.join(format!("pack-{}.tar", target.name()));
    let out = base.join(format!("pack-{}.tar.zst", target.name()));
    let mut entries: Vec<String> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect();
    entries.sort();
    // COPYFILE_DISABLE keeps the tar of macOS from adding `._` files.
    run(Command::new("tar")
        .env("COPYFILE_DISABLE", "1")
        .arg("-cf")
        .arg(&tar)
        .arg("-C")
        .arg(dir)
        .args(&entries))?;
    run(Command::new("zstd")
        .args(["-q", "-19", "-f", "--rm"])
        .arg(&tar)
        .arg("-o")
        .arg(&out))?;
    Ok(out)
}

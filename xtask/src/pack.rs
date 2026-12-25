//! The task `pack`: the prepared runtime of one target (design/architecture.md,
//! section 7.1). docs/pack.md describes what a pack holds.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

mod glibc;

use crate::{Result, describe, llvm_bin, root, run, rustc_value, sha256, sysroot};

/// A target that has a pack, and the name of its pack.
pub struct Target {
    /// The target of Rust, such as `x86_64-unknown-linux-musl`.
    pub triple: &'static str,
    os: &'static str,
    arch: &'static str,
    system: System,
}

/// The C library of a target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum System {
    /// The pack holds `libc.a`, and a program needs nothing of its machine.
    Musl,
    /// The pack links libraries for hosts that use the glibc of their machine,
    /// and no programs.
    Glibc,
    Darwin,
}

const TARGETS: [Target; 6] = [
    Target {
        triple: "x86_64-unknown-linux-musl",
        os: "linux",
        arch: "amd64",
        system: System::Musl,
    },
    Target {
        triple: "aarch64-unknown-linux-musl",
        os: "linux",
        arch: "arm64",
        system: System::Musl,
    },
    Target {
        triple: "x86_64-unknown-linux-gnu",
        os: "linux",
        arch: "amd64",
        system: System::Glibc,
    },
    Target {
        triple: "aarch64-unknown-linux-gnu",
        os: "linux",
        arch: "arm64",
        system: System::Glibc,
    },
    Target {
        triple: "aarch64-apple-darwin",
        os: "darwin",
        arch: "arm64",
        system: System::Darwin,
    },
    Target {
        triple: "x86_64-apple-darwin",
        os: "darwin",
        arch: "amd64",
        system: System::Darwin,
    },
];

/// The start files and libraries that a pack for Linux takes from
/// `self-contained` of the Rust release.
const MUSL_FILES: [&str; 5] = ["crt1.o", "crti.o", "crtn.o", "libc.a", "libunwind.a"];

/// The notice of the musl release in `libc.a` of the Rust release. The Rust
/// distribution does not carry it.
const MUSL_COPYRIGHT: &str = "xtask/licenses/musl-1.2.5-COPYRIGHT";

/// The license files for crates that publish none, by crate name: the
/// license of the repository of the crate.
const CRATE_LICENSES: [(&str, &str); 3] = [
    ("russh", "xtask/licenses/russh/LICENSE.txt"),
    ("russh-cryptovec", "xtask/licenses/russh/LICENSE.txt"),
    ("russh-util", "xtask/licenses/russh/LICENSE.txt"),
];

impl Target {
    /// The target of a Rust target triple, or an error that lists them.
    pub fn find(triple: &str) -> Result<&'static Target> {
        TARGETS.iter().find(|t| t.triple == triple).ok_or_else(|| {
            let all: Vec<_> = TARGETS.iter().map(|t| t.triple).collect();
            format!("no pack for {triple}; the targets are {}", all.join(", "))
        })
    }

    /// `<os>-<arch>`, such as `linux-amd64`, with `-gnu` for glibc.
    pub fn name(&self) -> String {
        let suffix = match self.system {
            System::Glibc => "-gnu",
            System::Musl | System::Darwin => "",
        };
        format!("{}-{}{suffix}", self.os, self.arch)
    }

    fn darwin(&self) -> bool {
        self.system == System::Darwin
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

/// The kind of a pack: what its runtime holds besides what every program
/// needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    /// The pack of programs that run on real machines.
    Normal,
    /// The pack of the conformance harness: the runtime with the cargo
    /// feature `world`, the scripted host of conformance/README.md, "Built
    /// programs".
    Test,
}

/// The part of the names of the module `world` in the IR of `rt.bc`, in the
/// legacy and in the v0 mangling of Rust.
const WORLD_MANGLED: &str = "6rcl_rt5world";

/// The prefix of the demangled names of the module `world`.
const WORLD_DEMANGLED: &str = "rcl_rt::world::";

impl Variant {
    /// The variant of a value of `--variant`.
    pub fn find(name: &str) -> Result<Variant> {
        match name {
            "test" => Ok(Variant::Test),
            _ => Err(format!("no pack variant {name:?}; the variant is test")),
        }
    }

    /// What the variant adds to the names of the pack and of its build.
    fn suffix(self) -> &'static str {
        match self {
            Variant::Normal => "",
            Variant::Test => "-test",
        }
    }
}

/// The name of a pack: `<os>-<arch>`, and `-test` for the variant `test`.
pub fn name(target: &Target, variant: Variant) -> String {
    format!("{}{}", target.name(), variant.suffix())
}

/// Refuses a tag that is not `v` and the version of the workspace. Every
/// program prints this version, and a published pack is never changed, so a
/// wrong one would stay.
pub fn check_tag(tag: &str) -> Result<()> {
    let version = env!("CARGO_PKG_VERSION");
    if tag == format!("v{version}") {
        return Ok(());
    }
    Err(format!(
        "the tag is {tag}, and the version in Cargo.toml is {version}, which programs print; \
         its tag is v{version}"
    ))
}

/// The task `pack`: builds the directory and the archive of the pack of a
/// target and prints the size of every part.
pub fn pack(triple: &str, variant: Variant) -> Result<()> {
    let target = Target::find(triple)?;
    let dir = build(target, variant)?;
    let archive = archive(&name(target, variant), &dir)?;
    println!("pack {} in {}", name(target, variant), dir.display());
    for (path, size) in sizes(&dir)? {
        println!("{size:>12}  {path}");
    }
    let size = fs::metadata(&archive).map_err(|e| e.to_string())?.len();
    println!("{size:>12}  {}", archive.display());
    Ok(())
}

/// Builds the directory of the pack of `target`, `target/packs/<name>/`,
/// and gives its path.
pub fn build(target: &Target, variant: Variant) -> Result<PathBuf> {
    if std::env::var_os("RUNCIL_SPEC_DIR").is_some_and(|v| !v.is_empty()) {
        return Err("RUNCIL_SPEC_DIR is set: a pack records the commit of spec.lock and the contract files of that commit, so it is built from the pinned files only".to_owned());
    }
    let root = root();
    let spec = rcl_spec::ensure(&root).map_err(|e| e.to_string())?;
    let lock = rcl_spec::Lock::read(&root).map_err(|e| e.to_string())?;
    let bin = llvm_bin()?;
    let remaps = remaps(&root)?;
    let rt = compile(&bin, target, variant, &remaps)?;

    let dir = root.join("target/packs").join(name(target, variant));
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    copy(&rt.bitcode, &dir.join("rt.bc"))?;
    copy(&rt.objects, &dir.join("rt.a"))?;
    native(&bin, target, &rt.native, &dir)?;
    let lib = sysroot()?
        .join("lib/rustlib")
        .join(target.triple)
        .join("lib");
    copy(&builtins(&lib)?, &dir.join("libcompiler_builtins.a"))?;
    if target.system == System::Musl {
        for name in MUSL_FILES {
            copy(&lib.join("self-contained").join(name), &dir.join(name))?;
        }
    }

    // llvm-dis writes the name of the file that it reads into the text, so
    // it reads the file by its name in the pack.
    let ir = run(Command::new(bin.join("llvm-dis"))
        .current_dir(&dir)
        .args(["rt.bc", "-o", "-"]))?;
    let module = Module::read(&ir)?;
    let abi = module.abi()?;
    module.check_operations()?;
    check_world(&bin, &dir, &ir, variant)?;
    write(&dir.join("abi.json"), &json_text(&module.abi_json(abi)))?;
    let layout = layout_symbol(&sha256(&dir.join("abi.json"))?);
    define_layout(&bin, target, &module, &layout, &rt.bitcode, &dir)?;
    write(
        &dir.join("abi.ll"),
        &(module.declarations(abi) + &layout_reference(&layout)),
    )?;
    if target.darwin() {
        let work = rt.bitcode.with_file_name("whole.dylib");
        write(
            &dir.join("libSystem.tbd"),
            &tbd(&bin, &module, &dir, &work)?,
        )?;
    }
    let mut stubs = Vec::new();
    match target.system {
        System::Glibc => {
            stubs = glibc::stubs(&bin, target, &module, &dir, &rt.bitcode)?;
            // The link mode `objects` is one of programs.
            let objects = dir.join("rt.a");
            fs::remove_file(&objects).map_err(|e| format!("{}: {e}", objects.display()))?;
        }
        System::Musl | System::Darwin => {}
    }
    if !target.darwin() {
        write(&dir.join("library.map"), LIBRARY_MAP)?;
    }
    licenses(target, &root, &dir)?;

    let mut pack = json!({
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
        "link": link(target, &module, &stubs)?,
        "files": digests(&dir)?,
    });
    if variant == Variant::Test {
        pack["variant"] = json!("test");
    }
    write(&dir.join("pack.json"), &json_text(&pack))?;
    check_paths(&dir, &ir, &scan_prefixes(remaps))?;
    Ok(dir)
}

/// The paths of the build machine that the compiler could write into a
/// pack, such as the file names of panic locations, each with the path that
/// replaces it: the workspace, the cargo home with the crates of the
/// registry, and the Rust sysroot.
///
/// rustc applies the last prefix that matches, so the sources of the
/// standard library, which are inside the sysroot, come last. They become
/// `/rustc/<commit>`, the paths that the standard library carries when the
/// component `rust-src` is not installed.
fn remaps(root: &Path) -> Result<Vec<(PathBuf, String)>> {
    let sysroot = sysroot()?;
    let commit = rustc_value("commit-hash:")?;
    let mut out = Vec::new();
    for (path, to) in [
        (root.to_path_buf(), ".".to_owned()),
        (cargo_home()?, "/cargo".to_owned()),
        (sysroot.clone(), "/rustc/sysroot".to_owned()),
        (
            sysroot.join("lib/rustlib/src/rust"),
            format!("/rustc/{commit}"),
        ),
    ] {
        for form in forms(path) {
            out.push((form, to.clone()));
        }
    }
    Ok(out)
}

/// The sources of `remaps` that the pack must not hold. A source that is
/// the same as its replacement, such as `CARGO_HOME=/cargo`, cannot be told
/// from its remapped form, so it is left out.
fn scan_prefixes(remaps: Vec<(PathBuf, String)>) -> Vec<PathBuf> {
    remaps
        .into_iter()
        .filter(|(from, to)| from.as_os_str() != to.as_str())
        .map(|(from, _)| from)
        .collect()
}

/// A path, and its form without symbolic links if that differs, such as
/// /private/tmp for /tmp on macOS. Either can reach the compiler.
fn forms(path: PathBuf) -> Vec<PathBuf> {
    match fs::canonicalize(&path) {
        Ok(real) if real != path => vec![real, path],
        _ => vec![path],
    }
}

/// The cargo home: `CARGO_HOME`, or `.cargo` in the home directory. Cargo
/// takes a relative `CARGO_HOME` from the working directory, and so does
/// this function, so that a path such as `.` never becomes a prefix to
/// search for.
fn cargo_home() -> Result<PathBuf> {
    if let Some(home) = std::env::var_os("CARGO_HOME").filter(|h| !h.is_empty()) {
        return std::path::absolute(&home)
            .map_err(|e| format!("CARGO_HOME {}: {e}", PathBuf::from(home).display()));
    }
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".cargo"))
        .ok_or_else(|| "neither CARGO_HOME nor HOME is set".to_owned())
}

/// The flags of rustc for `remaps`, for `CARGO_ENCODED_RUSTFLAGS`, which
/// separates them with 0x1f so that a path may hold a space.
fn remap_flags(remaps: &[(PathBuf, String)]) -> Result<String> {
    let mut flags = Vec::new();
    for (from, to) in remaps {
        let from = from
            .to_str()
            .ok_or_else(|| format!("{} is not UTF-8", from.display()))?;
        flags.push(format!("--remap-path-prefix={from}={to}"));
    }
    Ok(flags.join("\x1f"))
}

/// Fails if a file of the pack holds one of `prefixes`, a path of the build
/// machine. The strings of the bitcode are not aligned to bytes, so for
/// `rt.bc` its text `ir` is searched too.
fn check_paths(dir: &Path, ir: &str, prefixes: &[PathBuf]) -> Result<()> {
    let mut found = Vec::new();
    let mut search = |name: &str, data: &[u8]| {
        for prefix in prefixes {
            if contains(data, prefix.as_os_str().as_bytes()) {
                found.push(format!("{name} holds {}", prefix.display()));
            }
        }
    };
    search("the text of rt.bc", ir.as_bytes());
    for path in files(dir)? {
        let data = fs::read(dir.join(&path)).map_err(|e| format!("{path}: {e}"))?;
        search(&path, &data);
    }
    if found.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the pack holds paths of this machine:\n{}",
            found.join("\n")
        ))
    }
}

/// Whether `needle`, which is not empty, occurs in `data`.
fn contains(data: &[u8], needle: &[u8]) -> bool {
    let Some((first, rest)) = needle.split_first() else {
        return false;
    };
    let mut at = 0;
    while let Some(i) = data[at..].iter().position(|b| b == first) {
        let start = at + i + 1;
        if data[start..].starts_with(rest) {
            return true;
        }
        at = start;
    }
    false
}

/// The runtime of a target from one compilation: as bitcode, as a static
/// library of native objects, and the static libraries that build scripts
/// compiled from C and assembly, such as the one of `ring`.
struct Runtime {
    bitcode: PathBuf,
    objects: PathBuf,
    native: Vec<PathBuf>,
}

/// Builds the runtime for `target` with the profile `pack` and gives the
/// paths of its two forms. The task names the files, because their place in
/// the target directory of cargo changes between Rust releases. The flags
/// of `remaps` apply to every crate of the build, so that no path of the
/// build machine reaches the code.
fn compile(
    bin: &Path,
    target: &Target,
    variant: Variant,
    remaps: &[(PathBuf, String)],
) -> Result<Runtime> {
    let root = root();
    // Cargo runs rustc in the root of the workspace. The paths of `--emit`
    // are relative to it, because cargo puts a hash of the arguments into
    // the name of the object in `rt.a`, and an absolute path would make the
    // pack differ by directory.
    let build =
        Path::new("target/packs/build").join(format!("{}{}", target.triple, variant.suffix()));
    let dir = root.join(&build);
    let bitcode = dir.join("rt.bc");
    let objects = dir.join("rt.a");
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !bitcode.exists() || !objects.exists() {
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
    emit.push(build.join("rt.bc"));
    emit.push(",link=");
    emit.push(build.join("rt.a"));
    // The build runs in the workspace, so it gets the cargo home that the
    // remaps name, also when CARGO_HOME is relative to another directory.
    let mut cargo = Command::new(env!("CARGO"));
    cargo
        .current_dir(&root)
        .env("CARGO_HOME", cargo_home()?)
        .env("CARGO_ENCODED_RUSTFLAGS", remap_flags(remaps)?)
        .env_remove("RUSTFLAGS")
        .env(c_flags_name(target), c_flags(remaps)?);
    let ar = bin.join("llvm-ar");
    let names = ar_names(target);
    if names.iter().all(|name| std::env::var_os(name).is_none()) {
        // The `ar` of Apple leaves the ELF objects of a Linux target out of
        // the archive and ends with 0.
        cargo.env(&names[0], &ar);
    }
    if target.darwin() && std::env::var_os("MACOSX_DEPLOYMENT_TARGET").is_none() {
        // rustc takes its own default, and the C compiler that `cc` runs
        // takes the version of the SDK: the objects of C would ask for a
        // newer system than the program.
        cargo.env("MACOSX_DEPLOYMENT_TARGET", deployment_target(target)?);
    }
    let messages = run(cargo
        .args(["rustc", "--quiet", "--package", "rcl-rt-pack"])
        .args(match variant {
            Variant::Normal => &[][..],
            Variant::Test => &["--features", "world"][..],
        })
        .args(["--profile", "pack", "--crate-type", "staticlib"])
        .args(["--message-format", "json-render-diagnostics"])
        .args(["--target", target.triple, "--"])
        .arg(emit))?;
    for path in [&bitcode, &objects] {
        if !path.exists() {
            return Err(format!("cargo rustc wrote no {}", path.display()));
        }
    }
    Ok(Runtime {
        bitcode,
        objects,
        native: native_libraries(&messages, &ar)?,
    })
}

/// Writes `rt-native.a` with the objects of the static libraries `libs`,
/// and takes those objects out of `rt.a`, which holds them too. `rt.bc`
/// needs them, and with one copy in the pack both link modes name the
/// file. Without such libraries the archive is empty.
fn native(bin: &Path, target: &Target, libs: &[PathBuf], dir: &Path) -> Result<()> {
    let ar = bin.join("llvm-ar");
    let format = archive_format(target);
    let archive = dir.join("rt-native.a");
    // `L` adds the members of each archive in the place of the archive.
    // llvm-ar writes the time 0 and the owner 0 by default.
    run(Command::new(&ar)
        .arg(format)
        .arg("qcL")
        .arg(&archive)
        .args(libs))?;
    let objects = dir.join("rt.a");
    let held: BTreeSet<String> = members(&ar, &objects)?.into_iter().collect();
    let native: BTreeSet<String> = members(&ar, &archive)?.into_iter().collect();
    let twice: Vec<&String> = native.intersection(&held).collect();
    if !twice.is_empty() {
        run(Command::new(&ar)
            .arg(format)
            .arg("d")
            .arg(&objects)
            .args(&twice))?;
    }
    let left: Vec<String> = members(&ar, &objects)?
        .into_iter()
        .filter(|m| native.contains(m))
        .collect();
    if !left.is_empty() {
        return Err(format!("rt.a still holds objects of rt-native.a: {left:?}"));
    }
    Ok(())
}

/// The option of `llvm-ar` for the format of the archives of `target`.
fn archive_format(target: &Target) -> &'static str {
    if target.darwin() {
        "--format=darwin"
    } else {
        "--format=gnu"
    }
}

/// The name of the symbol that stands for the layout of the interface, from
/// the SHA-256 of `abi.json`, which holds all that a generated module knows
/// about the runtime.
fn layout_symbol(digest: &str) -> String {
    format!("rcl_layout_{digest}")
}

/// Adds an object that defines the symbol `layout` to `rt-native.a`, which
/// every link mode names. `bitcode` is a file of the build directory, where
/// the object is made.
fn define_layout(
    bin: &Path,
    target: &Target,
    module: &Module,
    layout: &str,
    bitcode: &Path,
    dir: &Path,
) -> Result<()> {
    let source = bitcode.with_file_name("rcl_layout.ll");
    let object = bitcode.with_file_name("rcl_layout.o");
    write(
        &source,
        &format!(
            "source_filename = \"rcl_layout\"\ntarget datalayout = \"{}\"\ntarget triple = \"{}\"\n\n@{layout} = hidden constant i8 0\n",
            module.datalayout, module.triple
        ),
    )?;
    run(Command::new(bin.join("llc"))
        .arg("-filetype=obj")
        .arg(&source)
        .arg("-o")
        .arg(&object))?;
    run(Command::new(bin.join("llvm-ar"))
        .arg(archive_format(target))
        .arg("qc")
        .arg(dir.join("rt-native.a"))
        .arg(&object))?;
    Ok(())
}

/// The end of `abi.ll`: a reference to the symbol `layout`. `llvm.used`
/// keeps it in the program, so a link with a pack of another layout fails
/// and names the symbol. `llvm.used` alone would not do: LLVM writes no
/// reference for a declaration that it lists. The symbol is hidden, so a
/// shared library cannot leave it to the program that loads it.
fn layout_reference(layout: &str) -> String {
    format!(
        "; The layout that this module is made for: the SHA-256 of abi.json. Only a pack with the same layout defines the symbol.\n\
         @{layout} = external hidden constant i8\n\
         @rcl_layout = internal constant ptr @{layout}\n\
         @llvm.used = appending global [1 x ptr] [ptr @rcl_layout], section \"llvm.metadata\"\n"
    )
}

/// The names of the members of an archive, read with the program `ar`.
fn members(ar: &Path, archive: &Path) -> Result<Vec<String>> {
    Ok(run(Command::new(ar).arg("t").arg(archive))?
        .lines()
        .map(str::to_owned)
        .collect())
}

/// The two variables in which `cc` looks for the archiver of `target` only,
/// such as `AR_x86_64_unknown_linux_musl`.
fn ar_names(target: &Target) -> [String; 2] {
    let triple = target.triple;
    [triple.replace('-', "_"), triple.to_owned()].map(|name| format!("AR_{name}"))
}

/// The variable of `cc` with the flags of the C compiler for `target`
/// only, such as `CFLAGS_aarch64_apple_darwin`.
fn c_flags_name(target: &Target) -> String {
    format!("CFLAGS_{}", target.triple.replace('-', "_"))
}

/// The flags of the C compiler: no debug information, as for the Rust
/// code of the profile `pack`, where `ring` asks for it (`cc` puts these
/// flags last, so they win), and the paths of `remaps`. `cc` splits the
/// variable at white space, so a path with a space cannot be remapped.
fn c_flags(remaps: &[(PathBuf, String)]) -> Result<String> {
    let mut flags = vec!["-g0".to_owned()];
    for (from, to) in remaps {
        let from = from
            .to_str()
            .ok_or_else(|| format!("{} is not UTF-8", from.display()))?;
        if from.contains(char::is_whitespace) {
            return Err(format!(
                "{from} holds white space, so the C compiler cannot be told to remap it"
            ));
        }
        flags.push(format!("-ffile-prefix-map={from}={to}"));
    }
    Ok(flags.join(" "))
}

/// The default system version of rustc for a darwin target, such as `11.0`.
fn deployment_target(target: &Target) -> Result<String> {
    let text = run(Command::new("rustc")
        .args(["--print", "deployment-target", "--target"])
        .arg(target.triple))?;
    text.trim()
        .strip_prefix("MACOSX_DEPLOYMENT_TARGET=")
        .map(str::to_owned)
        .ok_or_else(|| {
            format!(
                "rustc prints no deployment target for {}: {text}",
                target.triple
            )
        })
}

/// The static libraries that build scripts link, from the messages of
/// cargo: for `cargo:rustc-link-lib=static=NAME`, the file `libNAME.a` in
/// one of the directories that the script names. `rt.a` holds their
/// objects, `rt.bc` refers to them. A library of another kind cannot go
/// into a pack and fails the build, and so does one without objects, which
/// `ar` finds: a program that needs its functions could not be linked.
fn native_libraries(messages: &str, ar: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for line in messages.lines().filter(|l| l.starts_with('{')) {
        let message: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        if message["reason"] != "build-script-executed" {
            continue;
        }
        let package = message["package_id"].as_str().unwrap_or_default();
        let strings = |key: &str| -> Vec<String> {
            message[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        };
        let dirs: Vec<PathBuf> = strings("linked_paths")
            .iter()
            .map(|p| PathBuf::from(p.split_once('=').map_or(p.as_str(), |(_, path)| path)))
            .collect();
        for lib in strings("linked_libs") {
            let (kind, name) = lib.split_once('=').unwrap_or(("", &lib));
            let kind = kind.split(':').next().unwrap_or_default();
            if kind != "static" {
                return Err(format!(
                    "{package} links the library {lib}, and a pack holds static libraries only"
                ));
            }
            let file = format!("lib{name}.a");
            let path = dirs
                .iter()
                .map(|d| d.join(&file))
                .find(|p| p.is_file())
                .ok_or_else(|| format!("{package} links {file}, which none of {dirs:?} holds"))?;
            if members(ar, &path)?.is_empty() {
                return Err(format!(
                    "{package} links the static library {name}, and {} holds no object: the \
                     archiver of the build script left out the objects of this target. Cargo \
                     keeps the archive, so clean the package before you try another archiver: \
                     cargo clean --profile pack --target <target> --package {package}",
                    path.display()
                ));
            }
            out.push(path);
        }
    }
    Ok(out)
}

/// Fails if the runtime of a normal pack holds code of the module `world`,
/// which only the variant `test` has, or if that of a test pack holds none,
/// so that the check can see such code: the text of `rt.bc` and the
/// symbols of `rt.a`.
fn check_world(bin: &Path, dir: &Path, ir: &str, variant: Variant) -> Result<()> {
    let symbols = run(Command::new(bin.join("llvm-nm"))
        .arg("--demangle")
        .arg(dir.join("rt.a")))?;
    let found = [
        ("rt.bc", ir.contains(WORLD_MANGLED)),
        ("rt.a", symbols.contains(WORLD_DEMANGLED)),
    ];
    for (file, holds) in found {
        match (variant, holds) {
            (Variant::Normal, true) => {
                return Err(format!(
                    "{file} of a normal pack holds code of rcl_rt::world, which only the variant test has"
                ));
            }
            (Variant::Test, false) => {
                return Err(format!(
                    "{file} of a test pack holds no code of rcl_rt::world, so the check cannot see it"
                ));
            }
            _ => {}
        }
    }
    Ok(())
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
    /// operations and the session types that `abi.json` lists, and the one of
    /// the selection.
    fn check_operations(&self) -> Result<()> {
        let mut want: Vec<&str> = rcl_rt::abi::operations()
            .iter()
            .map(|(symbol, _)| *symbol)
            .chain(rcl_rt::abi::sessions().iter().map(|(symbol, _)| *symbol))
            .chain([SELECTION])
            .collect();
        want.sort_unstable();
        let got: Vec<&str> = self.data.iter().map(|d| d.name.as_str()).collect();
        if got == want {
            Ok(())
        } else {
            Err(format!(
                "the bitcode defines the data symbols {got:?}, and rcl_rt::abi lists {want:?}"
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
            "; The functions and the data symbols of the runtime, interface {abi}. Written by `cargo xtask pack` from rt.bc.\n"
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
            "properties": describe::kinds(&rcl_rt::abi::tables::PROPERTIES),
            "type_kinds": describe::kinds(rcl_rt::abi::TYPE_KINDS),
            "operations": describe::operations(&rcl_rt::abi::operations()),
            "param_origins": describe::kinds(&rcl_rt::abi::tables::ORIGINS),
            "session_kinds": describe::kinds(&rcl_rt::abi::tables::SESSION_KINDS),
            "sessions": describe::sessions(&rcl_rt::abi::sessions()),
            "results": describe::results(&[
                ("sequence", rcl_rt::engine::sequence_result()),
                ("repeated", rcl_rt::engine::repeated_result()),
            ]),
            "step_frame": describe::kinds(&rcl_rt::engine::STEP_FRAME),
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

/// The symbol of the pass that selects steps by their tags.
const SELECTION: &str = "rcl_selection";

/// The data symbol of a line `@rcl_op_... = ... constant <type> ...`,
/// `@rcl_session_... = ...` or `@rcl_selection = ...` of IR text, if the
/// line defines one.
fn data_symbol(line: &str) -> Result<Option<Data>> {
    let Some((prefix, rest)) = ["rcl_op_", "rcl_session_", SELECTION].iter().find_map(|p| {
        line.strip_prefix('@')
            .and_then(|l| l.strip_prefix(p))
            .map(|rest| (*p, rest))
    }) else {
        return Ok(None);
    };
    let (name, rest) = rest
        .split_once(" = ")
        .ok_or_else(|| format!("no definition in {line:?}"))?;
    let mut words = rest.split(' ');
    let keyword = words
        .find(|w| matches!(*w, "constant" | "global"))
        .ok_or_else(|| format!("{prefix}{name} is neither a constant nor a global"))?;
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
        name: format!("{prefix}{name}"),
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
        .arg(dir.join("rt-native.a"))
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
/// `rt.a`. Both take `rt-native.a`. `{pack}` stands for the directory of
/// the pack, `{input}` for the bitcode of the scenario and `{output}` for
/// the program.
///
/// `library` links a shared library with `rt.bc`. `{symbol}` is the function
/// that it exports and `{name}` its file name. A pack for glibc has only this
/// one, with the files `stubs` in the place of the libraries of the system.
fn link(target: &Target, module: &Module, stubs: &[String]) -> Result<Value> {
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
                "-adhoc_codesign",
                "-dead_strip",
                "--lto-O1",
                "-u", "_rust_eh_personality",
                "{input}",
                runtime,
                "{pack}/rt-native.a",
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
                "{pack}/rt-native.a",
                "{pack}/libunwind.a",
                "{pack}/libc.a",
                "{pack}/libcompiler_builtins.a",
                "{pack}/crtn.o",
                "-o", "{output}",
            ],
        };
        list.into_iter().map(str::to_owned).collect()
    };
    let library = match target.system {
        System::Darwin => {
            let mut library = args("{pack}/rt.bc");
            library.extend(
                [
                    "-dylib",
                    "-install_name",
                    "@rpath/{name}",
                    "-exported_symbol",
                    "_{symbol}",
                ]
                .map(str::to_owned),
            );
            library
        }
        System::Musl | System::Glibc => elf_library(target.system, stubs),
    };
    let mut link = json!({
        "flavor": if darwin.is_some() { "darwin" } else { "gnu" },
        "library": library,
    });
    if target.system != System::Glibc {
        link["merged"] = args("{pack}/rt.bc").into();
        link["objects"] = args("{pack}/rt.a").into();
    }
    Ok(link)
}

/// The version script of a shared library for Linux: it exports the function
/// `<name>_library` and nothing of the runtime.
const LIBRARY_MAP: &str = "{ global: *_library; local: *; };\n";

/// The arguments of `rust-lld` for a shared library for Linux.
///
/// With glibc, every symbol that is not weak comes from one of `stubs`. With
/// musl the symbols of the C library stay undefined, and the library names no
/// file that it needs: a program with musl has the one C library already, and
/// its file has another name on each distribution.
fn elf_library(system: System, stubs: &[String]) -> Vec<String> {
    let mut args = vec![
        "-shared",
        "--gc-sections",
        "--eh-frame-hdr",
        "-z",
        "noexecstack",
        "--lto-O1",
        "-u",
        "rust_eh_personality",
        "-soname",
        "{name}",
        "--version-script",
        "{pack}/library.map",
        "{input}",
        "{pack}/rt.bc",
        "{pack}/rt-native.a",
    ];
    if system == System::Musl {
        args.push("{pack}/libunwind.a");
    }
    args.push("{pack}/libcompiler_builtins.a");
    if system == System::Glibc {
        args.extend(["-z", "defs", "--as-needed"]);
    }
    let mut args: Vec<String> = args.into_iter().map(str::to_owned).collect();
    args.extend(stubs.iter().map(|name| format!("{{pack}}/{name}")));
    args.extend(["-o", "{output}"].map(str::to_owned));
    args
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
    if target.system == System::Musl {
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
            // The crate itself has no license file; the repository that
            // publishes it has one, kept in xtask/licenses/.
            let kept = CRATE_LICENSES
                .iter()
                .find(|(prefix, _)| {
                    name.strip_prefix(prefix)
                        .and_then(|rest| rest.strip_prefix('-'))
                        .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()))
                })
                .map(|(_, file)| root.join(file));
            let Some(kept) = kept else {
                return Err(format!(
                    "the crate {name} in {} has no license file",
                    dir.display()
                ));
            };
            let file = kept.file_name().unwrap_or_default();
            copy(&kept, &out.join("crates").join(&name).join(file))?;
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

/// Packs the directory into `target/packs/pack-<name>.tar.zst`.
///
/// The same files give the same archive. The task writes the tar itself,
/// because the tar programs of macOS and Linux need different options for
/// this: the entries are sorted by path, each directory before what it
/// holds, and every entry has the time 0, the owner 0, the group 0, and the
/// mode 0644, or 0755 for a directory and for a file that may be executed.
fn archive(name: &str, dir: &Path) -> Result<PathBuf> {
    let base = dir.parent().unwrap_or(dir);
    let tar = base.join(format!("pack-{name}.tar"));
    let out = base.join(format!("pack-{name}.tar.zst"));
    let mut entries: BTreeMap<PathBuf, bool> = BTreeMap::new();
    for path in files(dir)? {
        let path = PathBuf::from(path);
        for parent in path.ancestors().skip(1) {
            if !parent.as_os_str().is_empty() {
                entries.insert(parent.to_path_buf(), true);
            }
        }
        entries.insert(path, false);
    }
    let mut data = Vec::new();
    for (path, is_dir) in entries {
        let name = path
            .to_str()
            .ok_or_else(|| format!("{} is not UTF-8", path.display()))?;
        if is_dir {
            tar_header(&mut data, &format!("{name}/"), 0o755, 0, b'5')?;
            continue;
        }
        let full = dir.join(&path);
        let content = fs::read(&full).map_err(|e| format!("{}: {e}", full.display()))?;
        let executable = fs::metadata(&full)
            .map_err(|e| format!("{}: {e}", full.display()))?
            .permissions()
            .mode()
            & 0o111
            != 0;
        let mode = if executable { 0o755 } else { 0o644 };
        tar_header(&mut data, name, mode, content.len(), b'0')?;
        data.extend_from_slice(&content);
        data.resize(data.len().next_multiple_of(512), 0);
    }
    // The end of the archive: two blocks of zeros.
    data.resize(data.len() + 1024, 0);
    fs::write(&tar, &data).map_err(|e| format!("{}: {e}", tar.display()))?;
    run(Command::new("zstd")
        .args(["-q", "-19", "-f", "--rm"])
        .arg(&tar)
        .arg("-o")
        .arg(&out))?;
    Ok(out)
}

/// Appends the header of an entry of a tar archive in the ustar format,
/// with the time 0, the owner 0 and the group 0. `kind` is `b'0'` for a
/// file and `b'5'` for a directory.
fn tar_header(data: &mut Vec<u8>, name: &str, mode: u32, size: usize, kind: u8) -> Result<()> {
    if name.len() > 100 {
        return Err(format!(
            "{name}: a path in a pack has at most 100 bytes in the archive"
        ));
    }
    let mut header = [0u8; 512];
    let mut put = |at: usize, bytes: &[u8]| header[at..at + bytes.len()].copy_from_slice(bytes);
    put(0, name.as_bytes());
    put(100, format!("{mode:07o}\0").as_bytes());
    put(108, b"0000000\0");
    put(116, b"0000000\0");
    put(124, format!("{size:011o}\0").as_bytes());
    put(136, b"00000000000\0");
    put(148, b"        ");
    put(156, &[kind]);
    put(257, b"ustar\0");
    put(263, b"00");
    let sum: u32 = header.iter().map(|b| u32::from(*b)).sum();
    header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    data.extend_from_slice(&header);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::Command;

    use super::{check_tag, contains, llvm_bin, native_libraries, run, scan_prefixes, tar_header};

    #[test]
    fn a_release_has_the_tag_of_its_version() {
        let version = env!("CARGO_PKG_VERSION");
        assert_eq!(check_tag(&format!("v{version}")), Ok(()));
        for tag in ["v99.0.0", version, &format!("v{version}-rc.1"), "v", ""] {
            let error = check_tag(tag).expect_err(tag);
            assert!(error.contains(&format!("its tag is v{version}")), "{error}");
        }
    }

    /// A source that equals its replacement is not searched for: the
    /// remapped paths would match it.
    #[test]
    fn a_remap_onto_itself_is_not_searched() {
        let remaps = vec![
            (PathBuf::from("/home/a/work"), ".".to_owned()),
            (PathBuf::from("/cargo"), "/cargo".to_owned()),
            (
                PathBuf::from("/home/a/.rustup"),
                "/rustc/sysroot".to_owned(),
            ),
        ];
        assert_eq!(
            scan_prefixes(remaps),
            [
                PathBuf::from("/home/a/work"),
                PathBuf::from("/home/a/.rustup")
            ]
        );
    }

    #[test]
    fn contains_finds_a_path_anywhere() {
        let rows: [(&[u8], &[u8], bool); 6] = [
            (b"/home/a/.cargo/x.rs", b"/home/a/.cargo", true),
            (b"x\0/home/a/.cargo", b"/home/a/.cargo", true),
            (b"/home/a/.carg", b"/home/a/.cargo", false),
            (b"//home/a", b"/home/a", true),
            (b"", b"/home", false),
            (b"/cargo/registry", b"/home", false),
        ];
        for (data, needle, want) in rows {
            assert_eq!(contains(data, needle), want, "{needle:?} in {data:?}");
        }
    }

    /// The `ar` of Apple makes an archive without the objects of Linux and
    /// ends with 0. A pack with it links no program that needs them.
    #[test]
    fn a_static_library_without_objects_is_refused() {
        let ar = llvm_bin().unwrap().join("llvm-ar");
        let dir = std::env::temp_dir().join(format!("xtask-native-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let object = dir.join("part.o");
        std::fs::write(&object, "an object").unwrap();
        let archive = |name: &str| dir.join(format!("lib{name}.a"));
        run(Command::new(&ar).arg("qc").arg(archive("empty"))).unwrap();
        run(Command::new(&ar)
            .arg("qc")
            .arg(archive("full"))
            .arg(&object))
        .unwrap();
        let messages = |lib: &str| {
            serde_json::json!({
                "reason": "build-script-executed",
                "package_id": "crypto@1.0.0",
                "linked_libs": [format!("static={lib}")],
                "linked_paths": [format!("native={}", dir.display())],
            })
            .to_string()
        };
        let full = native_libraries(&messages("full"), &ar);
        let empty = native_libraries(&messages("empty"), &ar);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(full, Ok(vec![archive("full")]));
        let error = empty.expect_err("an empty archive");
        assert!(
            error.contains("crypto@1.0.0 links the static library empty"),
            "{error}"
        );
    }

    /// A header has the fields of ustar at their places, with the time, the
    /// owner and the group 0, and a checksum that a reader accepts: the sum
    /// of its bytes with the checksum field read as spaces.
    #[test]
    fn a_tar_header_is_fixed_but_for_name_mode_size_and_kind() {
        let mut data = Vec::new();
        tar_header(&mut data, "licenses/LICENSE", 0o644, 1075, b'0').unwrap();
        assert_eq!(data.len(), 512);
        assert_eq!(&data[..16], b"licenses/LICENSE");
        assert_eq!(&data[100..108], b"0000644\0");
        assert_eq!(&data[108..124], b"0000000\x000000000\0");
        assert_eq!(&data[124..136], b"00000002063\0");
        assert_eq!(&data[136..148], b"00000000000\0");
        assert_eq!(data[156], b'0');
        assert_eq!(&data[257..265], b"ustar\x0000");
        let stored = std::str::from_utf8(&data[148..154]).unwrap();
        let stored = u32::from_str_radix(stored, 8).unwrap();
        let mut copy = data.clone();
        copy[148..156].copy_from_slice(b"        ");
        let sum: u32 = copy.iter().map(|b| u32::from(*b)).sum();
        assert_eq!(stored, sum);
        assert!(tar_header(&mut data, &"x".repeat(101), 0o644, 0, b'0').is_err());
    }
}

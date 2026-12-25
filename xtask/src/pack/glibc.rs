//! The stubs of the libraries of a system with glibc. A shared library of a
//! scenario names the files that it needs, such as `libc.so.6`, and a version
//! for each symbol. The linker takes both from a stub: a shared library with
//! the name, the symbols and the versions, and without code.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Module, Target, write};
use crate::{Result, run, rustc_value};

/// The oldest glibc that a library works with. It is the first one that holds
/// threads and `dlsym` in `libc.so.6`, and the one of RHEL 9. Debian 12 and
/// Ubuntu 22.04 have a newer one.
const OLDEST: &str = "GLIBC_2.34";

/// The oldest libgcc, of GCC 7. The unwinder has not changed since GCC 4.2.
const OLDEST_GCC: &str = "GCC_7.0.0";

/// A symbol of a library of the system.
struct Symbol {
    /// The letter of `nm`.
    kind: char,
    version: String,
}

/// Writes a stub for each library of the system that the whole runtime uses,
/// and gives their names. The versions come from the libraries of this
/// machine: a newer glibc keeps every old version of a symbol, so the newest
/// one up to [`OLDEST`] is the same on every machine.
pub(super) fn stubs(
    bin: &Path,
    target: &Target,
    module: &Module,
    dir: &Path,
    bitcode: &Path,
) -> Result<Vec<String>> {
    let host = rustc_value("host:")?;
    if host != target.triple {
        return Err(format!(
            "the pack for {} is built on such a machine, because it takes the versions of the \
             symbols from the C library: this one is {host}",
            target.triple
        ));
    }
    let loader = match target.arch {
        "amd64" => "ld-linux-x86-64.so.2",
        _ => "ld-linux-aarch64.so.1",
    };
    let mut files = Vec::new();
    for name in ["libc.so.6", "libm.so.6", "libgcc_s.so.1", loader] {
        let path = run(Command::new("cc").arg(format!("-print-file-name={name}")))?;
        let path = PathBuf::from(path.trim());
        if !path.is_absolute() {
            return Err(format!("cc finds no {name}"));
        }
        files.push((name, symbols(bin, &path)?));
    }
    let mut stubs: BTreeMap<&str, BTreeMap<String, &Symbol>> = BTreeMap::new();
    let mut missing = Vec::new();
    for (name, weak) in imports(bin, dir, bitcode)? {
        let found = files
            .iter()
            .find_map(|(file, symbols)| Some((*file, symbols.get(&name)?)));
        match found {
            Some((file, symbol)) => {
                stubs.entry(file).or_default().insert(name, symbol);
            }
            // The standard library asks for a newer function with a weak
            // symbol, and does without it.
            None if weak => {}
            None => missing.push(name),
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "the runtime uses {}, which {OLDEST} does not have",
            missing.join(", ")
        ));
    }
    for (file, symbols) in &stubs {
        stub(bin, module, dir, bitcode, file, symbols)?;
    }
    Ok(stubs.into_keys().map(str::to_owned).collect())
}

/// What a shared library of the whole runtime takes from the system, and
/// whether each symbol is weak.
fn imports(bin: &Path, dir: &Path, bitcode: &Path) -> Result<BTreeSet<(String, bool)>> {
    let whole = bitcode.with_file_name("whole.so");
    // Without a version script the library exports, and so keeps, every
    // function of the runtime.
    run(Command::new(bin.join("rust-lld"))
        .args(["-flavor", "gnu", "-shared", "--gc-sections", "--lto-O1"])
        .args(["-u", "rust_eh_personality"])
        .arg(dir.join("rt.bc"))
        .arg(dir.join("rt-native.a"))
        .arg(dir.join("libcompiler_builtins.a"))
        .arg("-o")
        .arg(&whole))?;
    let list = run(Command::new(bin.join("llvm-nm"))
        .args(["-D", "--undefined-only"])
        .arg(&whole))?;
    let mut out = BTreeSet::new();
    for line in list.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [kind, name] = words[..] else {
            return Err(format!("an undefined symbol of llvm-nm: {line:?}"));
        };
        out.insert((name.to_owned(), kind == "w"));
    }
    Ok(out)
}

/// The symbols that the library `path` defines, each with its newest version
/// up to the oldest release.
fn symbols(bin: &Path, path: &Path) -> Result<BTreeMap<String, Symbol>> {
    let list = run(Command::new(bin.join("llvm-nm"))
        .args(["-D", "--defined-only"])
        .arg(path))?;
    let mut out: BTreeMap<String, Symbol> = BTreeMap::new();
    for line in list.lines() {
        // `000000000009bf30 T pthread_create@@GLIBC_2.34`, and one `@` for a
        // version that is not the default.
        let mut words = line.split_whitespace().rev();
        let (Some(symbol), Some(kind)) = (words.next(), words.next()) else {
            continue;
        };
        let Some((name, version)) = symbol.split_once('@') else {
            continue;
        };
        let version = version.trim_start_matches('@');
        let oldest = [OLDEST, OLDEST_GCC]
            .into_iter()
            .find(|oldest| numbers(oldest).0 == numbers(version).0);
        // Private versions, such as GLIBC_PRIVATE, have no number.
        if oldest.is_none_or(|oldest| numbers(version) > numbers(oldest)) {
            continue;
        }
        if out
            .get(name)
            .is_some_and(|known| numbers(&known.version) > numbers(version))
        {
            continue;
        }
        out.insert(
            name.to_owned(),
            Symbol {
                kind: kind.chars().next().unwrap_or('T'),
                version: version.to_owned(),
            },
        );
    }
    Ok(out)
}

/// The name and the numbers of a version such as `GLIBC_2.2.5`. A version
/// without numbers has no name.
fn numbers(version: &str) -> (&str, Vec<u32>) {
    let (name, rest) = version.rsplit_once('_').unwrap_or_default();
    let numbers: Option<Vec<u32>> = rest.split('.').map(|n| n.parse().ok()).collect();
    match numbers {
        Some(numbers) => (name, numbers),
        None => ("", Vec::new()),
    }
}

/// Writes the stub `file` into the pack.
fn stub(
    bin: &Path,
    module: &Module,
    dir: &Path,
    bitcode: &Path,
    file: &str,
    symbols: &BTreeMap<String, &Symbol>,
) -> Result<()> {
    let mut ir = format!(
        "source_filename = \"{file}\"\ntarget datalayout = \"{}\"\ntarget triple = \"{}\"\n\n",
        module.datalayout, module.triple
    );
    let mut versions: BTreeMap<(&str, Vec<u32>), Vec<&str>> = BTreeMap::new();
    for (name, symbol) in symbols {
        ir += &match symbol.kind.to_ascii_uppercase() {
            'B' | 'D' | 'R' | 'V' => format!("@{name} = global ptr null\n"),
            _ => format!("define void @{name}() {{ ret void }}\n"),
        };
        let names = versions.entry(numbers(&symbol.version)).or_default();
        names.push(name);
    }
    let mut map = String::new();
    for ((name, numbers), symbols) in versions {
        let numbers: Vec<String> = numbers.iter().map(u32::to_string).collect();
        map += &format!(
            "{name}_{} {{ global: {}; }};\n",
            numbers.join("."),
            symbols.join("; ")
        );
    }
    let [source, object, script] =
        ["ll", "o", "map"].map(|form| bitcode.with_file_name(format!("{file}.{form}")));
    write(&source, &ir)?;
    write(&script, &map)?;
    run(Command::new(bin.join("llc"))
        .args(["-filetype=obj", "-relocation-model=pic"])
        .arg(&source)
        .arg("-o")
        .arg(&object))?;
    run(Command::new(bin.join("rust-lld"))
        .args(["-flavor", "gnu", "-shared", "-soname", file])
        .arg("--version-script")
        .arg(&script)
        .arg(&object)
        .arg("-o")
        .arg(dir.join(file)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_compared_by_their_numbers() {
        assert_eq!(numbers("GLIBC_2.2.5"), ("GLIBC", vec![2, 2, 5]));
        assert!(numbers("GLIBC_2.4") < numbers(OLDEST));
        assert!(numbers("GLIBC_2.35") > numbers(OLDEST));
        assert!(numbers("GCC_4.2.0") < numbers(OLDEST_GCC));
        assert_eq!(numbers("GLIBC_PRIVATE").0, "");
        assert_eq!(numbers("").0, "");
    }
}

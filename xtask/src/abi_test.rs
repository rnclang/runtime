//! The task `abi-test`: links modules written by hand against a pack in
//! both link modes, as `runcil build` and `runcil run` will, checks that a
//! program holds no symbol of an operation that it does not use, and runs
//! the programs. With a test pack, it also runs the run cases of the
//! scripted host (the module `world`).

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;

use serde_json::{Value, json};

use crate::pack::{self, Target, Variant};
use crate::{Result, host_target, llvm_bin, root, run, world};

/// What the test program must do for each command line: the arguments,
/// the exit status, the standard output, and a text in the standard error.
const CASES: [(&[&str], i32, &str, &str); 13] = [
    (
        &[],
        0,
        "[\"Hello, world one two three\",0,3,true,true,false,{}]\n",
        "Hello, world\n",
    ),
    (
        &["Ann", "--count=5"],
        0,
        "[\"Hello, Ann one two three\",0,6,true,true,false,{\"name\":\"Ann\",\"count\":5}]\n",
        "ok       Print Ann",
    ),
    (
        &["--label=env=prod", "--label", "a=x=y"],
        0,
        "[\"Hello, world one two three\",0,3,true,true,false,{\"label\":{\"a\":\"x=y\",\"env\":\"prod\"}}]\n",
        "Hello, world\n",
    ),
    (
        &["--verbose", "Ann"],
        0,
        "[\"Hello, Ann one two three\",0,3,true,true,false,{\"name\":\"Ann\"}]\n",
        "Hello, Ann one two three\nok       Print Ann",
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
        &["nobody"],
        1,
        "",
        "RCL5005 ConditionFailed at main.rcl:10:1",
    ),
    (
        &["--count=x"],
        2,
        "",
        "--count: \"x\" is not a value of the type int",
    ),
    // The step that the output reads runs, and the greeting does not.
    (
        &["--tags=show"],
        0,
        "[\"Hello, world one two three\",0,3,true,true,false,{}]\n",
        "ok       Print world",
    ),
    (
        &["--tags=greet"],
        0,
        "",
        "the run writes no output: the output reads the result of the step at main.rcl:10:1",
    ),
    (&["--list-tags"], 0, "greet\nshow\n", ""),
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
/// the programs if this machine can. A test pack has the same interface,
/// and its programs run the same without `RUNCIL_WORLD`.
pub fn abi_test(triple: &str, variant: Variant) -> Result<()> {
    let target = Target::find(triple)?;
    let pack = pack::build(target, variant)?;
    let read = |name: &str| -> Result<Value> {
        let path = pack.join(name);
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    };
    let manifest = read("pack.json")?;
    let abi = read("abi.json")?;
    crate::abi_doc::update(&abi, true)?;
    check_coverage(&abi)?;

    let bin = llvm_bin()?;
    let dir = root()
        .join("target/abi-test")
        .join(pack::name(target, variant));
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let library = assemble(&bin, &pack, &manifest, &dir, "library")?;
    let inventory = assemble(&bin, &pack, &manifest, &dir, "inventory")?;
    let libraries = check_library(&bin, &pack, &manifest, &library, &inventory, &dir)?;
    let host = host_target()?;
    let runs = target.runs_on(Target::find(&host)?);
    if runs {
        run_host(target, &libraries, &dir)?;
    }
    check_layout(&bin, &pack, &manifest, &dir)?;
    if manifest["link"]["merged"].is_null() {
        println!("ok   the pack links libraries only");
        return Ok(());
    }

    let sample = assemble(&bin, &pack, &manifest, &dir, "abi")?;
    let lean = assemble(&bin, &pack, &manifest, &dir, "message")?;
    let suite = assemble(&bin, &pack, &manifest, &dir, "suite")?;
    let record = assemble(&bin, &pack, &manifest, &dir, "record")?;
    let functions = assemble(&bin, &pack, &manifest, &dir, "functions")?;
    let cases = assemble(&bin, &pack, &manifest, &dir, "cases")?;
    let mixed = assemble(&bin, &pack, &manifest, &dir, "inventory-cases")?;
    let net = assemble(&bin, &pack, &manifest, &dir, "net")?;
    let ssh = assemble(&bin, &pack, &manifest, &dir, "ssh")?;
    let world = match variant {
        Variant::Normal => None,
        Variant::Test => Some(assemble(&bin, &pack, &manifest, &dir, "world")?),
    };

    if variant == Variant::Normal {
        check_message(&bin, &pack, &manifest, &lean, &dir)?;
    }

    let mut programs = Vec::new();
    for mode in MODES {
        let library = link(&bin, &pack, &manifest, mode, &library, &dir)?;
        let program = link(&bin, &pack, &manifest, mode, &sample, &dir)?;
        let lean = link(&bin, &pack, &manifest, mode, &lean, &dir)?;
        let suite = link(&bin, &pack, &manifest, mode, &suite, &dir)?;
        let record = link(&bin, &pack, &manifest, mode, &record, &dir)?;
        let inventory = link(&bin, &pack, &manifest, mode, &inventory, &dir)?;
        let functions = link(&bin, &pack, &manifest, mode, &functions, &dir)?;
        let cases = link(&bin, &pack, &manifest, mode, &cases, &dir)?;
        let mixed = link(&bin, &pack, &manifest, mode, &mixed, &dir)?;
        let net = link(&bin, &pack, &manifest, mode, &net, &dir)?;
        let remote = link(&bin, &pack, &manifest, mode, &ssh, &dir)?;
        let world = match &world {
            Some(world) => Some(link(&bin, &pack, &manifest, mode, world, &dir)?),
            None => None,
        };
        // The sample uses `exec`, so a symbol of it shows that the check
        // can see one.
        let used = exec_symbols(&bin, &program)?;
        let mut unused = exec_symbols(&bin, &lean)?;
        unused.extend(exec_symbols(&bin, &suite)?);
        unused.extend(exec_symbols(&bin, &record)?);
        unused.extend(exec_symbols(&bin, &functions)?);
        unused.extend(exec_symbols(&bin, &cases)?);
        unused.extend(exec_symbols(&bin, &mixed)?);
        unused.extend(exec_symbols(&bin, &net)?);
        if used.is_empty() {
            return Err(format!(
                "{mode}: {} has no symbol of exec, so the symbol test cannot see one",
                program.display()
            ));
        }
        if !unused.is_empty() {
            return Err(format!(
                "{mode}: a message, test, record, function, case or network program holds symbols of exec {unused:?}"
            ));
        }
        // A shared dispatcher would retain every implementation in a
        // program that calls only a few standard functions. The report of a
        // dry run would do the same with the difference of a file, which
        // only `file` makes.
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
                    "rcl_rt::event::unified::",
                    "sha2::",
                ]
                .iter()
                .any(|name| s.contains(name))
                    // Functions with equal code become one, and the name that
                    // stays can be that of a type that the program lacks.
                    && !s.contains("::drop_glue::<")
            })?;
            if !unexpected.is_empty() {
                return Err(format!(
                    "{mode}: {} retains unused functions {unexpected:?}",
                    path.display()
                ));
            }
        }
        // The machine of the program comes with the operations that use
        // one. The sample has `exec`, so it shows that the check can see it.
        let machine = |s: &str| s.contains("local::Local as rcl_rt::host::Machine>::exec");
        let unused = symbols_matching(&bin, &lean, machine)?;
        if !unused.is_empty() || symbols_matching(&bin, &program, machine)?.is_empty() {
            return Err(format!(
                "{mode}: only a program with an operation on a machine holds the machine of the program: {} holds {unused:?}",
                lean.display()
            ));
        }
        // An inventory can also enter through a case. Only abi.ll has tags.
        // Check presence and absence on the same links as ssh.
        let all = [
            &program, &lean, &suite, &record, &inventory, &library, &functions, &cases, &net,
            &remote, &mixed,
        ];
        for path in all.into_iter().chain(&world) {
            let symbols = run(Command::new(bin.join("llvm-nm"))
                .args(["--demangle", "--defined-only", "--numeric-sort"])
                .arg(path))?;
            for (name, marker, needed) in [
                (
                    "inventory hosts",
                    "rcl_rt::cli::hosts::",
                    path == &inventory || path == &mixed,
                ),
                (
                    "tag selection",
                    "rcl_rt::engine::tags::Walk",
                    path == &program,
                ),
            ] {
                let found = symbols.lines().find(|line| line.contains(marker));
                if needed && found.is_none() {
                    return Err(format!(
                        "{mode}: {} lacks {name} ({marker})",
                        path.display()
                    ));
                }
                if !needed && let Some(symbol) = found {
                    return Err(format!(
                        "{mode}: {} holds unused {name}: {symbol}",
                        path.display()
                    ));
                }
            }
            let (bytes, client) = client_code(&symbols);
            if path == &remote && bytes < CLIENT_CODE {
                return Err(format!(
                    "{mode}: {} opens an ssh session and holds only {bytes} bytes of the ssh client",
                    path.display()
                ));
            }
            if path != &remote && bytes >= CLIENT_CODE {
                return Err(format!(
                    "{mode}: {} holds {bytes} bytes of the ssh client {client:?}",
                    path.display()
                ));
            }
        }
        println!("ok   {mode}: checked exec, inventory hosts, tag selection and ssh");
        check_ssh_size(&bin, &pack, &manifest, mode, &ssh, &dir)?;
        programs.push((
            mode, program, lean, suite, record, inventory, library, functions, cases, net, world,
            remote, mixed,
        ));
    }

    if !runs {
        println!("skip this machine ({host}) cannot run a program for {triple}");
        return Ok(());
    }
    let mut outputs = Vec::new();
    for (
        mode,
        program,
        lean,
        suite,
        record,
        inventory,
        library,
        functions,
        cases,
        net,
        world,
        remote,
        mixed,
    ) in &programs
    {
        let Some(out) = run_cases(mode, triple, program)? else {
            return Ok(());
        };
        let lean_out = start(lean)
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
        run_history(mode, program, &dir)?;
        run_closed(mode, program, cases, &dir)?;
        run_suite(mode, suite)?;
        run_record(mode, record, &dir)?;
        run_inventory(mode, inventory, mixed, &dir)?;
        run_library(mode, library)?;
        run_functions(mode, functions)?;
        run_program_of_cases(mode, cases)?;
        run_net(mode, net, &dir)?;
        let help = start(remote)
            .arg("--help")
            .output()
            .map_err(|e| format!("{}: {e}", remote.display()))?;
        if !help.status.success() {
            return Err(format!(
                "{}: {}, stderr {:?}",
                remote.display(),
                help.status,
                String::from_utf8_lossy(&help.stderr)
            ));
        }
        println!("ok   {mode}: the program with ssh and sudo loads its tables");
        if let Some(world) = world {
            world::run(mode, world)?;
            world::run_invalid(mode, world, r#"{"case":0,"args":{}}"#)?;
            world::run_invalid(mode, program, "")?;
        }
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
    let help = start(program)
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
            serde_json::json!({"hosts": ["web", "db"], "port": 8080}),
        ),
        (
            "explicit.json",
            r#"{"server":{"hosts":[],"port":null,"zone":"eu"}}"#,
            serde_json::json!({"hosts":[],"port":null,"zone":"eu"}),
        ),
        (
            "plain.yaml",
            "server: {hosts: [web, 1.20]}\n",
            serde_json::json!({"hosts": ["web", "1.20"], "port": 8080}),
        ),
    ];
    // The place of a value that does not fit, also outside the limits.
    let invalid = [
        (
            "invalid.yaml",
            "server: {hosts: [web, null]}\n",
            "/server/hosts/1",
        ),
        (
            "invalid.json",
            r#"{"server":{"hosts":["web",1]}}"#,
            "/server/hosts/1",
        ),
        ("low.yaml", "server: {hosts: [], port: 0}\n", "/server/port"),
        (
            "high.json",
            r#"{"server":{"hosts":[],"port":65536}}"#,
            "/server/port",
        ),
    ];
    let cases = cases.map(|(name, data, want)| (name, data, Ok(want)));
    let invalid = invalid.map(|(name, data, place)| (name, data, Err(place)));
    for (name, data, expected) in cases.into_iter().chain(invalid) {
        let path = dir.join(name);
        fs::write(&path, data).map_err(|e| e.to_string())?;
        let out = start(program)
            .arg("--args-file")
            .arg(&path)
            .output()
            .map_err(|e| e.to_string())?;
        let ok = match expected {
            Ok(want) => {
                out.status.success()
                    && serde_json::from_slice::<Value>(&out.stdout).ok() == Some(want)
            }
            Err(place) => {
                out.status.code() == Some(2)
                    && out.stdout.is_empty()
                    && String::from_utf8_lossy(&out.stderr).contains(place)
            }
        };
        if !ok {
            return Err(format!("{mode}: binding a record from {name}: {out:?}"));
        }
    }
    println!("ok   {mode}: bind a record from YAML and JSON");
    Ok(())
}

/// `--inventory` gives a parameter its hosts, and `--limit` selects them. An
/// error of the file has its place.
fn run_inventory(mode: &str, program: &Path, mixed: &Path, dir: &Path) -> Result<()> {
    let path = dir.join("hosts.yaml");
    let run = |text: &str| {
        fs::write(&path, text).map_err(|e| e.to_string())?;
        start(program)
            .arg0("inventory")
            .arg("--inventory")
            .arg(&path)
            .arg("--limit=web")
            .output()
            .map_err(|e| e.to_string())
    };
    let hosts = "hosts:\n  db: {}\n  www: {groups: [web], vars: {weight: 2}}\n";
    let want = serde_json::json!({"hosts": [
        {"name": "www", "port": 22, "groups": ["web"], "vars": {"weight": 2}},
    ]});
    let out = run(hosts)?;
    if !out.status.success() || serde_json::from_slice::<Value>(&out.stdout).ok() != Some(want) {
        return Err(format!("{mode}: the hosts of an inventory: {out:?}"));
    }
    let case = |input| {
        run_case(
            start(mixed)
                .arg("--inventory")
                .arg(&path)
                .arg("--limit=web"),
            input,
        )
    };
    let out = case(r#"{"case":1,"args":{}}"#)?;
    let typed = json!({"hosts": [
        {"name": "www", "port": 22, "groups": ["web"], "vars": {"$map": {"weight": 2}}},
    ]});
    if !out.status.success() || serde_json::from_slice::<Value>(&out.stdout).ok() != Some(typed) {
        return Err(format!(
            "{mode}: the inventory case of a mixed program: {out:?}"
        ));
    }
    let plain = r#"{"case":0,"args":{}}"#;
    let out = run_case(&mut start(mixed), plain)?;
    if !out.status.success() || !out.stdout.is_empty() {
        return Err(format!(
            "{mode}: the empty case of a mixed program: {out:?}"
        ));
    }
    let out = case(plain)?;
    if out.status.code() != Some(2) || !String::from_utf8_lossy(&out.stderr).contains("--inventory")
    {
        return Err(format!("{mode}: the case without an inventory: {out:?}"));
    }
    let out = run("hosts:\n  www: {port: x, groups: [web]}\n")?;
    let place = "hosts.yaml:2:15: RCL6103";
    if out.status.code() != Some(2) || !String::from_utf8_lossy(&out.stderr).contains(place) {
        return Err(format!("{mode}: an invalid inventory: {out:?}"));
    }
    println!("ok   {mode}: bind the hosts of an inventory");
    Ok(())
}

/// The program that calls its library as a host does writes the events to
/// standard error, and the description and the result to standard output.
fn run_library(mode: &str, program: &Path) -> Result<()> {
    let out = start(program).output().map_err(|e| e.to_string())?;
    let lines = |bytes: &[u8]| -> Vec<Value> {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(|line| serde_json::from_str(line).unwrap_or_default())
            .collect()
    };
    let (stdout, events) = (lines(&out.stdout), lines(&out.stderr));
    let kinds: Vec<&Value> = events.iter().map(|e| &e["event"]).collect();
    let good = out.status.success()
        && kinds == ["started", "finished", "end"]
        && stdout.len() == 2
        && stdout[0]["secrets"][0]["name"] == "token"
        && stdout[1] == json!({"status": 0, "output": "0", "end": events[2]});
    if !good {
        return Err(format!("{mode}: a run of a library: {out:?}"));
    }
    println!("ok   {mode}: a library gives its events and its result");
    Ok(())
}

/// Links the shared libraries of `library.ll` and `inventory.ll`, and checks
/// what they hold.
fn check_library(
    bin: &Path,
    pack: &Path,
    manifest: &Value,
    library: &Path,
    inventory: &Path,
    dir: &Path,
) -> Result<[PathBuf; 2]> {
    let (extension, table, prefix) = match manifest["link"]["flavor"].as_str() {
        Some("darwin") => ("dylib", "--extern-only", "_"),
        _ => ("so", "--dynamic", ""),
    };
    let shared = |input: &Path, name: &str| -> Result<PathBuf> {
        let output = dir.join(format!("lib{name}.{extension}"));
        let symbol = format!("{name}_library");
        link_to(bin, pack, manifest, "library", input, &output, &symbol, &[])?;
        let exported = run(Command::new(bin.join("llvm-nm"))
            .args([table, "--defined-only", "--format=just-symbols"])
            .arg(&output))?;
        if exported.trim() != format!("{prefix}{symbol}") {
            return Err(format!("{} exports {exported:?}", output.display()));
        }
        Ok(output)
    };
    let libraries = [shared(library, "site")?, shared(inventory, "fleet")?];
    let hosts = |s: &str| s.contains("rcl_rt::cli::hosts::");
    let unused = symbols_matching(bin, &libraries[0], hosts)?;
    if !unused.is_empty() || symbols_matching(bin, &libraries[1], hosts)?.is_empty() {
        return Err(format!(
            "only a library that names rcl_library_hosts holds the code of a run over hosts: {} holds {unused:?}",
            libraries[0].display()
        ));
    }
    // What only a program does to its process (library.md, section 7).
    let process = |s: &str| {
        [
            "rcl_rt::secure::no_core_dumps",
            "rcl_rt::cli::signals::watch",
        ]
        .iter()
        .any(|name| s.contains(name))
    };
    let unused = symbols_matching(bin, &libraries[0], process)?;
    if !unused.is_empty() {
        return Err(format!(
            "{} holds what only a program needs: {unused:?}",
            libraries[0].display()
        ));
    }
    println!("ok   a library exports one function");
    Ok(libraries)
}

/// Compiles `library.c` with the header of the specification and runs it with
/// the two libraries.
fn run_host(target: &Target, libraries: &[PathBuf; 2], dir: &Path) -> Result<()> {
    let source = text(&rcl_spec::dir().join("spec/library.md"))?;
    let header = source
        .split_once("```c\n")
        .and_then(|(_, rest)| rest.split_once("```"))
        .ok_or("library.md has no header")?
        .0;
    let path = dir.join("library.h");
    fs::write(&path, header).map_err(|e| format!("{}: {e}", path.display()))?;
    let program = dir.join("library-host");
    // The host has the C library of the target and loads it at its start.
    let (compiler, args): (&str, &[&str]) = match target.triple {
        "x86_64-apple-darwin" => ("cc", &["-arch", "x86_64"]),
        "aarch64-apple-darwin" => ("cc", &["-arch", "arm64"]),
        t if t.ends_with("-musl") => ("musl-gcc", &["-pthread"]),
        _ => ("cc", &["-pthread"]),
    };
    run(Command::new(compiler)
        .args(["-std=gnu11", "-Wall", "-Wextra", "-Werror"])
        .args(args)
        .arg("-I")
        .arg(dir)
        .arg(root().join("crates/rcl-rt-pack/tests/library.c"))
        .arg("-o")
        .arg(&program))?;
    let inventory = dir.join("fleet.yaml");
    let hosts = "hosts:\n  db: {}\n  www: {groups: [web]}\n";
    fs::write(&inventory, hosts).map_err(|e| e.to_string())?;
    let history = dir.join("library-history");
    let out = Command::new(&program)
        .env("RUNCIL_HISTORY", &history)
        .args(libraries)
        .arg(&inventory)
        .output();
    let out = match out {
        Ok(out) => out,
        Err(e) if e.raw_os_error() == Some(BAD_ARCH) => {
            println!(
                "skip this machine cannot run a program for {}: {e}",
                target.triple
            );
            return Ok(());
        }
        Err(e) => return Err(format!("{}: {e}", program.display())),
    };
    if !out.status.success() || !out.stdout.is_empty() || !out.stderr.is_empty() {
        return Err(format!("the host of two libraries: {out:?}"));
    }
    if history.exists() {
        return Err(format!("a library wrote a record to {}", history.display()));
    }
    println!("ok   a host runs two libraries, and its process stays as it was");
    Ok(())
}

/// A program of cases runs the case that standard input names, binds the
/// typed arguments, and writes the output in the typed notation: the
/// standard input, the exit status, the standard output, and a text in the
/// standard error (conformance/README.md, "Starting a case").
const CASE_RUNS: [(&str, i32, &str, &str); 6] = [
    (
        r#"{"case":0,"args":{"data":{"$bytes":"AAE="},"wait":{"$duration":"1m30s"}}}"#,
        0,
        "[{\"$bytes\":\"AAE=\"},{\"$duration\":\"1m30s\"}]\n",
        r#""event":"end""#,
    ),
    (
        r#"{"case":0,"args":{"data":{"$bytes":""}}}"#,
        0,
        "[{\"$bytes\":\"\"},{\"$duration\":\"1s\"}]\n",
        r#""status":"success""#,
    ),
    (
        r#"{"args":{"server":{"zone":"eu","port":null,"host":"db"}},"case":1}"#,
        0,
        "{\"host\":\"db\",\"port\":null,\"zone\":\"eu\"}\n",
        r#""event":"end""#,
    ),
    (
        r#"{"case":2,"args":{}}"#,
        2,
        "",
        "cases: the case 2 is not in the program, which has 2 cases",
    ),
    (
        r#"{"case":1,"args":{"server":{"host":1}}}"#,
        2,
        "",
        "cases: args: server: RCL6103 at /host",
    ),
    (
        r#"{"case":0,"args":{}}"#,
        2,
        "",
        "cases: the parameter data is required: give it with --data",
    ),
];

/// Sends the request to a program of cases and closes standard input.
fn run_case(command: &mut Command, input: &str) -> Result<std::process::Output> {
    let program = PathBuf::from(command.get_program());
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    child
        .stdin
        .take()
        .ok_or("the standard input of the program of cases is not a pipe")?
        .write_all(input.as_bytes())
        .map_err(|e| format!("{}: {e}", program.display()))?;
    child
        .wait_with_output()
        .map_err(|e| format!("{}: {e}", program.display()))
}

/// Runs the program of cases with each row of [`CASE_RUNS`], with the
/// option `--events json` as the harness passes it.
fn run_program_of_cases(mode: &str, program: &Path) -> Result<()> {
    let mut failed = Vec::new();
    for (input, status, stdout, stderr) in CASE_RUNS {
        let out = run_case(
            start(program).arg0("cases").args(["--events", "json"]),
            input,
        )?;
        let got_out = String::from_utf8_lossy(&out.stdout);
        let got_err = String::from_utf8_lossy(&out.stderr);
        if out.status.code() != Some(status) || got_out != stdout || !got_err.contains(stderr) {
            failed.push(format!(
                "{mode}: the program of cases with {input}: status {:?}, want {status}\nstdout: {got_out:?}\nwant:   {stdout:?}\nstderr: {got_err:?}\nwant a part: {stderr:?}",
                out.status.code()
            ));
        }
    }
    if !failed.is_empty() {
        return Err(failed.join("\n\n"));
    }
    println!("ok   {mode}: a program of cases runs the case that standard input names");
    Ok(())
}

/// The answer of the server of [`run_net`], and its digest.
const PAGE: &str = "one";
const PAGE_DIGEST: &str = "7692c3ad3540bb803c020b3aee66cd8887123234ea0c6e7143c0add73ff431ed";

/// The program `net` gets a page and downloads it from a server on
/// 127.0.0.1. The digest of the download runs code of `ring` in the linked
/// program. A second run finds the file with that digest and sends only
/// the first request.
fn run_net(mode: &str, program: &Path, dir: &Path) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let to = dir.join(format!("page-{mode}"));
    if to.exists() {
        fs::remove_file(&to).map_err(|e| format!("{}: {e}", to.display()))?;
    }
    // The server says what it got before it answers, and lives as long as
    // the task.
    let (got, requests) = mpsc::channel();
    thread::spawn(move || -> std::io::Result<()> {
        loop {
            let (stream, _) = listener.accept()?;
            let mut request = BufReader::new(&stream).lines();
            let _ = got.send(request.next().transpose()?.unwrap_or_default());
            while request.next().transpose()?.is_some_and(|l| !l.is_empty()) {}
            write!(
                &stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{PAGE}",
                PAGE.len()
            )?;
        }
    });
    for run in ["first", "second"] {
        let out = start(program)
            .arg(format!("--url=http://127.0.0.1:{port}/page"))
            .arg(format!("--to={}", to.display()))
            .arg(format!("--digest={PAGE_DIGEST}"))
            .env_remove("http_proxy")
            .env_remove("all_proxy")
            .env_remove("ALL_PROXY")
            .output()
            .map_err(|e| format!("{}: {e}", program.display()))?;
        let want = format!("[200,\"{PAGE}\",false]\n");
        if !out.status.success() || out.stdout != want.as_bytes() {
            return Err(format!(
                "{mode}: the {run} run of the network program: {}, stdout {:?}, stderr {:?}",
                out.status,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    let content = fs::read_to_string(&to).map_err(|e| format!("{}: {e}", to.display()))?;
    // Two requests of the first run and one of the second.
    let lines: Vec<String> = requests.try_iter().collect();
    if content != PAGE || lines != ["GET /page HTTP/1.1"; 3] {
        return Err(format!(
            "{mode}: the network program wrote {content:?} and sent {lines:?}"
        ));
    }
    println!("ok   {mode}: the network program gets a page and downloads it once");
    Ok(())
}

/// The modules of the test, without the extension, in
/// `crates/rcl-rt-pack/tests`.
const MODULES: [&str; 12] = [
    "abi",
    "message",
    "suite",
    "record",
    "inventory",
    "inventory-cases",
    "library",
    "functions",
    "cases",
    "net",
    "world",
    "ssh",
];

/// The largest program with one `message`, linked as runcil links it: 2.2 MB
/// (design/runtime.md, section 10). Every program has a client for TLS,
/// because `--otlp` sends any run to a collector. The program for
/// `linux/amd64` is the largest.
const MESSAGE_LIMIT: u64 = 2_200_000;

/// The largest program with `ssh` and `sudo`, linked as runcil links it:
/// 4.2 MB (design/runtime.md, section 10).
const SSH_LIMIT: u64 = 4_200_000;

/// Fails if a function of `abi.json` is named by no module of the test, so
/// that each export is called at least once.
fn check_coverage(abi: &Value) -> Result<()> {
    let mut texts = Vec::new();
    for name in MODULES {
        texts.push(module_text(name)?);
    }
    let functions = abi["functions"]
        .as_array()
        .ok_or("abi.json has no functions")?;
    let missing: Vec<&str> = functions
        .iter()
        .filter_map(|f| f["name"].as_str())
        .filter(|name| !texts.iter().any(|text| names(text, name)))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "no module of crates/rcl-rt-pack/tests calls {}",
            missing.join(", ")
        ));
    }
    println!(
        "ok   the modules of the test call each of the {} functions",
        functions.len()
    );
    Ok(())
}

/// Whether the IR `text` names the global `@symbol` and not only a longer
/// name that starts with it.
fn names(text: &str, symbol: &str) -> bool {
    let token = format!("@{symbol}");
    text.match_indices(&token).any(|(at, _)| {
        !text[at + token.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || "_.$-".contains(c))
    })
}

/// Every standard function returns the expected value: the program runs
/// its tests, prints nothing and exits with 0.
fn run_functions(mode: &str, program: &Path) -> Result<()> {
    let out = start(program)
        .output()
        .map_err(|e| format!("{}: {e}", program.display()))?;
    if !out.status.success() || !out.stdout.is_empty() || !out.stderr.is_empty() {
        return Err(format!(
            "{mode}: the program of the standard functions: {}, stdout {:?}, stderr {:?}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    println!("ok   {mode}: every standard function returns the expected value");
    Ok(())
}

/// A test program has no arguments to bind and no scenario output.
fn run_suite(mode: &str, program: &Path) -> Result<()> {
    for count in 0..=2 {
        let out = start(program)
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

/// Fails unless every link mode of the pack refuses the module `library` made
/// for a pack of another layout, with an error that names the symbol of that
/// layout.
fn check_layout(bin: &Path, pack: &Path, manifest: &Value, dir: &Path) -> Result<()> {
    let digest = manifest["files"]["abi.json"]
        .as_str()
        .ok_or("pack.json has no digest of abi.json")?;
    let other = "0".repeat(digest.len());
    let abi = text(&pack.join("abi.ll"))?;
    if !abi.contains(&format!("@rcl_layout_{digest} = external hidden")) {
        return Err(format!(
            "abi.ll does not refer to the symbol of its layout, rcl_layout_{digest}"
        ));
    }
    let abi = abi.replace(digest, &other);
    let module = assemble_with(bin, manifest, dir, "library", "other-layout", &abi)?;
    let output = dir.join("other-layout");
    let modes = ["merged", "objects", "library"];
    for mode in modes {
        if manifest["link"][mode].is_null() {
            continue;
        }
        let symbol = "site_library";
        match link_to(bin, pack, manifest, mode, &module, &output, symbol, &[]) {
            Err(e) if e.contains(&format!("rcl_layout_{other}")) => {}
            Err(e) => {
                return Err(format!(
                    "{mode}: the link of a module for another layout fails for another reason: {e}"
                ));
            }
            Ok(()) => {
                return Err(format!(
                    "{mode}: a module for another layout links into {}",
                    output.display()
                ));
            }
        }
    }
    println!("ok   every link mode refuses a module for a pack of another layout");
    Ok(())
}

/// The text of a file.
fn text(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

/// The two entry points use the same inventory type and scenario.
fn module_text(name: &str) -> Result<String> {
    let tests = root().join("crates/rcl-rt-pack/tests");
    let mut source = String::new();
    if matches!(name, "inventory" | "inventory-cases") {
        source = text(&tests.join("inventory-program.ll"))?;
    }
    source.push_str(&text(&tests.join(format!("{name}.ll")))?);
    Ok(source)
}

/// Writes the module `crates/rcl-rt-pack/tests/<name>.ll` as a generated one
/// starts, with the triple, the data layout and `abi.ll` of the pack, and
/// assembles it into `<name>.bc` in `dir`.
fn assemble(bin: &Path, pack: &Path, manifest: &Value, dir: &Path, name: &str) -> Result<PathBuf> {
    assemble_with(bin, manifest, dir, name, name, &text(&pack.join("abi.ll"))?)
}

/// [`assemble`] with the text `abi` as `abi.ll`, into `<to>.bc`.
fn assemble_with(
    bin: &Path,
    manifest: &Value,
    dir: &Path,
    name: &str,
    to: &str,
    abi: &str,
) -> Result<PathBuf> {
    let module = format!(
        "target datalayout = \"{}\"\ntarget triple = \"{}\"\n\n{}\n{}",
        manifest["datalayout"].as_str().unwrap_or_default(),
        manifest["triple"].as_str().unwrap_or_default(),
        abi,
        module_text(name)?,
    );
    let source = dir.join(format!("{to}.ll"));
    let out = dir.join(format!("{to}.bc"));
    fs::write(&source, module).map_err(|e| format!("{}: {e}", source.display()))?;
    run(Command::new(bin.join("llvm-as"))
        .arg(&source)
        .arg("-o")
        .arg(&out))?;
    Ok(out)
}

/// Links the program with one `message` in the mode `merged`, as runcil
/// does by default, and checks its size.
fn check_message(
    bin: &Path,
    pack: &Path,
    manifest: &Value,
    input: &Path,
    dir: &Path,
) -> Result<()> {
    let size = stripped_size(bin, pack, manifest, "merged", input, dir)?;
    if size > MESSAGE_LIMIT {
        return Err(format!(
            "a program with one message has {size} bytes, more than {MESSAGE_LIMIT}: \
             make the runtime smaller, or raise MESSAGE_LIMIT in xtask/src/abi_test.rs \
             and give the reason in the pull request"
        ));
    }
    println!("ok   a program with one message has {size} bytes, the limit is {MESSAGE_LIMIT}");
    Ok(())
}

/// Links `input` without symbols and debug information, as runcil links
/// every program (`--strip-all` for ELF, `-S -x` for Mach-O), and gives the
/// size of the program.
fn stripped_size(
    bin: &Path,
    pack: &Path,
    manifest: &Value,
    mode: &str,
    input: &Path,
    dir: &Path,
) -> Result<u64> {
    let strip: &[&str] = match manifest["link"]["flavor"].as_str() {
        Some("darwin") => &["-S", "-x"],
        _ => &["--strip-all"],
    };
    let program = link_with(bin, pack, manifest, mode, input, dir, "-stripped", strip)?;
    let meta = fs::metadata(&program).map_err(|e| format!("{}: {e}", program.display()))?;
    Ok(meta.len())
}

/// Checks the size of `ssh.ll` as runcil links it.
fn check_ssh_size(
    bin: &Path,
    pack: &Path,
    manifest: &Value,
    mode: &str,
    input: &Path,
    dir: &Path,
) -> Result<()> {
    let size = stripped_size(bin, pack, manifest, mode, input, dir)?;
    if size > SSH_LIMIT {
        return Err(format!(
            "{mode}: the program with ssh and sudo has {size} bytes, more than {SSH_LIMIT}"
        ));
    }
    println!(
        "ok   {mode}: the program with ssh and sudo holds the client and has {:.2} MB",
        size as f64 / 1e6
    );
    Ok(())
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
    link_with(bin, pack, manifest, mode, input, dir, "", &[])
}

/// [`link`] with the arguments `extra` after those of `pack.json`, into
/// `<input name>-<mode><suffix>`.
#[allow(clippy::too_many_arguments)] // The parts of one link.
fn link_with(
    bin: &Path,
    pack: &Path,
    manifest: &Value,
    mode: &str,
    input: &Path,
    dir: &Path,
    suffix: &str,
    extra: &[&str],
) -> Result<PathBuf> {
    let stem = input.file_stem().unwrap_or_default().to_string_lossy();
    let program = dir.join(format!("{stem}-{mode}{suffix}"));
    link_to(bin, pack, manifest, mode, input, &program, "", extra)?;
    Ok(program)
}

/// Links `input` into `output` in a link mode. `symbol` is the function that
/// a library exports.
#[allow(clippy::too_many_arguments)] // The parts of one link.
fn link_to(
    bin: &Path,
    pack: &Path,
    manifest: &Value,
    mode: &str,
    input: &Path,
    output: &Path,
    symbol: &str,
    extra: &[&str],
) -> Result<()> {
    let name = output.file_name().unwrap_or_default().to_string_lossy();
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
                    ("output", &output.to_string_lossy()),
                    ("symbol", symbol),
                    ("name", &name),
                ],
            )
        })
        .collect();
    run(Command::new(bin.join("rust-lld"))
        .args(["-flavor", flavor])
        .args(&args)
        .args(extra))?;
    if cfg!(target_os = "macos") && flavor == "darwin" {
        run(Command::new("codesign")
            .args(["--verify", "--strict"])
            .arg(output))?;
    }
    Ok(())
}

/// The symbols of a program that belong to the operation `exec`: its data
/// symbol and the Rust items of `rcl_rt::op::exec`.
fn exec_symbols(bin: &Path, program: &Path) -> Result<Vec<String>> {
    symbols_matching(bin, program, |s| {
        s.contains("rcl_op_exec") || s.contains("rcl_rt::op::exec")
    })
}

/// From this many bytes of functions named after the ssh client on, a
/// program holds it, which takes about 1 MB. Below it, it holds none: rustc
/// merges functions with the same code, such as two instances of a generic
/// of the standard library, and the one that stays can have the name of a
/// copy in the client. Such functions take a few hundred bytes in a program
/// without ssh.
const CLIENT_CODE: u64 = 16 * 1024;

/// The bytes and names of ssh client functions in a list of symbols sorted
/// by address. The size is the distance to the next function.
fn client_code(text: &str) -> (u64, Vec<String>) {
    let functions: Vec<(u64, &str)> = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, ' ');
            let address = u64::from_str_radix(parts.next()?, 16).ok()?;
            let kind = parts.next()?;
            let name = parts.next()?;
            matches!(kind, "t" | "T").then_some((address, name))
        })
        .collect();
    let mut bytes = 0;
    let mut names = Vec::new();
    for (i, (address, name)) in functions.iter().enumerate() {
        if client_symbol(name) {
            let next = functions.get(i + 1).map_or(*address, |f| f.0);
            bytes += next - address;
            names.push((*name).to_owned());
        }
    }
    (bytes, names)
}

/// Whether a demangled symbol belongs to the ssh client. Its cryptography
/// does not count, because the https client of every program has it too.
fn client_symbol(symbol: &str) -> bool {
    ["russh", "tokio"]
        .iter()
        .any(|name| names_crate(symbol, name))
}

/// Whether `symbol` names a path in the crate `name`, as `name::` or
/// `name_` after a character that cannot be part of a name, so that
/// `string::` is not taken for `ring::`.
fn names_crate(symbol: &str, name: &str) -> bool {
    symbol.match_indices(name).any(|(at, _)| {
        let before = symbol[..at].chars().next_back();
        let after = &symbol[at + name.len()..];
        !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            && (after.starts_with("::") || after.starts_with('_') || after.starts_with('['))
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

/// A command that starts a program, which writes no record of its run into
/// the home directory of the user.
fn start(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.env("RUNCIL_HISTORY", "off");
    command
}

/// Runs the program and looks in the record of its run for the files that
/// the module says it was built from.
fn run_history(mode: &str, program: &Path, dir: &Path) -> Result<()> {
    let mut command = start(program);
    command.arg("Ann");
    let (status, text) = recorded(&mut command, &dir.join("history"))?;
    let first = text.lines().next().unwrap_or_default();
    let start: Value = serde_json::from_str(first).map_err(|e| format!("{first}: {e}"))?;
    let digest: String = b"0123456789abcdef0123456789abcdef"
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let want = json!({"entry": "main.rcl", "tool": "runcil 0.3.1", "files": {"main.rcl": digest}});
    if !status.success() || start["program"] != want || start["args"] != json!({"name": "Ann"}) {
        return Err(format!("{mode}: {status}, the record {text}"));
    }
    println!("ok   {mode}: a run writes its record");
    Ok(())
}

/// Runs a program that writes the record of its run below `history`. Gives
/// its exit status and the text of the record.
fn recorded(command: &mut Command, history: &Path) -> Result<(ExitStatus, String)> {
    if history.exists() {
        fs::remove_dir_all(history).map_err(|e| format!("{}: {e}", history.display()))?;
    }
    let out = command
        .arg("--history")
        .arg(history)
        .output()
        .map_err(|e| format!("{command:?}: {e}"))?;
    let files: Vec<PathBuf> = fs::read_dir(history)
        .map_err(|e| format!("{}: {e}", history.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    let [file] = files.as_slice() else {
        return Err(format!("{command:?} wrote the records {files:?}, want one"));
    };
    let text = fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok((out.status, text))
}

/// Starts a program with each set of its standard descriptors closed. The
/// files that it opens would get their numbers, so its progress and its
/// output would be in the record of its run. A program of cases reads its
/// standard input, so only the other two are closed there.
fn run_closed(mode: &str, program: &Path, cases: &Path, dir: &Path) -> Result<()> {
    let input = dir.join("case.json");
    fs::write(&input, CASE_RUNS[0].0).map_err(|e| format!("{}: {e}", input.display()))?;
    let history = dir.join("history-closed");
    for closed in 0..16_u8 {
        let of_cases = closed & 8 != 0;
        if of_cases && closed & 1 != 0 {
            continue;
        }
        let mut command = start(if of_cases { cases } else { program });
        if of_cases {
            let file = fs::File::open(&input).map_err(|e| format!("{}: {e}", input.display()))?;
            command.stdin(file);
        } else {
            command.arg("Ann").stdin(Stdio::null());
        }
        // SAFETY: close(2) is async-signal-safe, and the command has put the
        // three descriptors in their places already.
        unsafe {
            command.pre_exec(move || {
                for fd in (0..3).filter(|fd| closed & (1 << fd) != 0) {
                    libc::close(fd);
                }
                Ok(())
            });
        }
        let (status, text) = recorded(&mut command, &history)?;
        let record = |line: &str| {
            serde_json::from_str::<Value>(line).is_ok_and(|v| v.get("record").is_some())
        };
        if !status.success() || text.lines().count() < 2 || !text.lines().all(record) {
            return Err(format!(
                "{mode}: {command:?} with the closed descriptors {:?}: {status}, the record {text}",
                (0..3)
                    .filter(|fd| closed & (1 << fd) != 0)
                    .collect::<Vec<_>>()
            ));
        }
    }
    println!("ok   {mode}: a closed standard descriptor damages no file of a program");
    Ok(())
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
        let out = match start(program).arg0("abi-test").args(args).output() {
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

/// The text without the times at the ends of its lines, which differ
/// between two runs: `in 0.0s` of the summary, and `(1.2s)` of a step that
/// took more than a second.
fn without_time(text: &str) -> String {
    let is_time = |s: &str| {
        s.starts_with(|c: char| c.is_ascii_digit())
            && s.ends_with(['s', 'm'])
            && s.chars().all(|c| c.is_ascii_digit() || ".hms".contains(c))
    };
    text.lines()
        .map(|l| {
            let step = l.strip_suffix(')').and_then(|l| l.rsplit_once(" ("));
            [l.rsplit_once(" in "), step]
                .into_iter()
                .flatten()
                .find(|(_, tail)| is_time(tail))
                .map_or(l, |(head, _)| head)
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
    use super::{client_symbol, expand, names, without_time};

    #[test]
    fn two_runs_that_take_different_times_print_the_same_text() {
        for (line, want) in [
            (
                "ok install in the background (1.2s)",
                "ok install in the background",
            ),
            ("failed exec (3m05s)", "failed exec"),
            (
                "Success: 2 ok, 1 changed in 0.0s",
                "Success: 2 ok, 1 changed",
            ),
            (
                "Success: 2 ok, 1 changed in 1h02m",
                "Success: 2 ok, 1 changed",
            ),
            // No times.
            (
                "exec at main.rcl:1:1 (try 2)",
                "exec at main.rcl:1:1 (try 2)",
            ),
            ("the parameter is in tests", "the parameter is in tests"),
            ("ok copy the files (5)", "ok copy the files (5)"),
        ] {
            assert_eq!(without_time(line), want);
        }
    }

    #[test]
    fn names_matches_whole_symbols() {
        let text = "call i32 @rcl_fn_regex_findAll(ptr %c)\n  ptr @rcl_fn_sort,";
        assert!(names(text, "rcl_fn_regex_findAll"));
        assert!(!names(text, "rcl_fn_regex_find"));
        assert!(names(text, "rcl_fn_sort"));
        assert!(!names(text, "rcl_fn_sortBy"));
    }

    #[test]
    fn client_symbols_are_told_from_others() {
        for (symbol, want) in [
            ("t tokio::runtime::park::Inner::park", true),
            ("t <tokio::io::Ready>::poll", true),
            ("t russh::client::connect", true),
            ("t russh_cryptovec::CryptoVec::new", true),
            ("t ring::digest::digest", false),
            ("T _ring_core_0_17_14__x25519_ge_scalarmult_base", false),
            (
                "t rustls::client::client_conn::ClientConfig::builder",
                false,
            ),
            ("t alloc::string::String::push", false),
            ("t rcl_rt::host::Mytokio::new", false),
        ] {
            assert_eq!(client_symbol(symbol), want, "{symbol}");
        }
    }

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

# Packs

A pack is the prepared runtime of one target: everything that `runcil` needs
to link a program for it, besides `rust-lld` of the Rust release
(design/architecture.md, section 7.1). `runcil` reads the arguments of the
linker from the pack, so a new target is a new pack and `runcil` does not
change.

```text
cargo xtask pack --target <triple>
```

builds the directory `target/packs/<os>-<arch>/` and the archive
`target/packs/pack-<os>-<arch>.tar.zst`, and prints the size of every file.
It needs `zstd`, and `tar` to unpack the specification on a fresh
checkout. It refuses to run with `RUNCIL_SPEC_DIR` set,
because a pack records the pinned commit of the specification.

| Target | Pack |
|---|---|
| `x86_64-unknown-linux-musl` | `linux-amd64` |
| `aarch64-unknown-linux-musl` | `linux-arm64` |
| `x86_64-unknown-linux-gnu` | `linux-amd64-gnu` |
| `aarch64-unknown-linux-gnu` | `linux-arm64-gnu` |
| `aarch64-apple-darwin` | `darwin-arm64` |
| `x86_64-apple-darwin` | `darwin-amd64` |

A pack for musl links programs, which need nothing of their machine, and
libraries for hosts with musl. A pack with `-gnu` links only libraries, for
hosts with glibc 2.34 or newer. One process holds one C library, so a host
with glibc cannot load a library of the other kind.

## Files

| File | musl | glibc | macOS | What it is |
|---|---|---|---|---|
| `rt.bc` | Yes | Yes | Yes | The bitcode of `rcl-rt-pack` as a static library, built with the profile `pack` (`opt-level = "z"`, fat LTO, one codegen unit, `panic = "abort"`). It holds the runtime, its crates and the parts of the Rust standard library that they reach |
| `rt.a` | Yes | | Yes | The same runtime from the same compilation as a static library of native objects, for the link mode `objects`. It also holds the objects of `compiler_builtins`, but not those of `rt-native.a` |
| `rt-native.a` | Yes | Yes | Yes | The objects that the build scripts of crates compile from C and assembly, such as the cryptography of `ring`, and the symbol of the layout, see below. `rt.bc` refers to them, and both link modes name the file |
| `libcompiler_builtins.a` | Yes | Yes | Yes | Native code of the Rust release, which Rust keeps out of link-time optimization |
| `crt1.o`, `crti.o`, `crtn.o`, `libc.a`, `libunwind.a` | Yes | | | musl 1.2.5 and the unwinder, from `self-contained` of the Rust release |
| `library.map` | Yes | Yes | | The version script of a shared library: it exports the functions `<name>_library` and nothing of the runtime |
| `libc.so.6`, `libgcc_s.so.1`, `ld-linux-x86-64.so.2` or `ld-linux-aarch64.so.1` | | Yes | | Stubs of the libraries of the system, see below |
| `libSystem.tbd` | | | Yes | A stub of the system library in the TBD format, version 4 |
| `abi.ll` | Yes | Yes | Yes | A declaration of every function and every data symbol of the runtime, and a reference to the symbol of the layout, for the start of a generated module |
| `abi.json` | Yes | Yes | Yes | The interface as data, see below |
| `pack.json` | Yes | Yes | Yes | See below |
| `licenses/` | Yes | Yes | Yes | See below |

The functions of `abi.ll` and `abi.json` are read from `rt.bc`: every
defined function with external linkage whose name starts with `rcl_`. A
parameter or a result of a type that docs/abi.md does not allow fails the
build. The data symbols are those of the operations, `rcl_op_…`, of the
session types, `rcl_session_…`, and `rcl_selection`. They are declared with
the type that they have in `rt.bc`, such as `<{ ptr, ptr }>`.

`abi.json` has these keys (design/architecture.md, section 5.6):

| Key | Value |
|---|---|
| `abi` | The number of the interface |
| `functions` | `[{"name", "result", "params"}]`, the types as LLVM writes them |
| `tables` | `[{"name", "fields": [{"name", "optional"}]}]`, the fields in their order, from the macro `table!` of the runtime |
| `kinds` | The numbers of the step kinds by name: `{"value": 0, "invocation": 1}` |
| `type_kinds` | The numbers of the type tags by name for [`rcl_type`](abi.md#rcl_type) |
| `param_origins` | The numbers of the places by name that give a parameter its value, for [`rcl_param`](abi.md#rcl_param) |
| `operations` | `[{"symbol", "name", "args", "result"}]`: the name as a plan has it, such as `core/exec`, the argument names, and the fields of the result in their order, from the constant `OpInfo` of each operation. Every result of an operation has this one layout: the common fields, then `output`, then the result fields of the contract |

The task fails if the data symbols of `rt.bc` differ from the lists of
`rcl_rt::abi::operations()` and `rcl_rt::abi::sessions()` with
`rcl_selection`.

`rt-native.a` also defines one symbol without a use at run time,
`rcl_layout_<digest>`, with the SHA-256 of `abi.json`, which `pack.json`
gives under `files`. The end of `abi.ll` refers to it. A module that was made
for a pack with other functions, tables or operations therefore does not
link, in any mode, and the error of the linker names the symbol that is
missing. Without it, the program would start and read wrong offsets. The
symbol is hidden: a shared library for musl may leave symbols to its host, but
not a hidden one.

`libSystem.tbd` lists the symbols that a link of the whole runtime imports,
plus `dyld_stub_binder`, which a program needs and a library does not. The
task makes the list at every build, and it is never a file in git: the
standard library of one Rust release imports other names than the one of
the release before.

The stubs of a pack for glibc do the same for Linux. A shared library names
the files that it needs, and a version for each symbol, such as
`dlsym@GLIBC_2.34` of `libc.so.6`. The linker takes both from a stub, a shared
library without code. The task reads the versions from the libraries of the
machine that builds the pack, so it runs on Linux with glibc and the same
processor, and takes the newest version up to 2.34. A newer glibc keeps the old
versions, so the machine does not change the pack. 2.34 is the first release
with threads and `dlsym` in `libc.so.6`, and the one of RHEL 9; Debian 12 and
Ubuntu 22.04 have a newer one. If the runtime uses a function that 2.34 lacks,
the build fails and names it. The standard library refers to some newer
functions with weak symbols and does without them. The workflow `Packs` loads
the two libraries of `cargo xtask abi-test` in a container of AlmaLinux 9 too. The unwinder is that of the
machine, `libgcc_s.so.1`, so a process has one.

A library for musl leaves the symbols of the C library undefined and names no
file that it needs: a program with musl holds them already.

## pack.json

| Key | Value |
|---|---|
| `target` | The target of Rust, such as `x86_64-apple-darwin` |
| `triple` | The triple of LLVM in `rt.bc`, such as `x86_64-apple-macosx10.12.0`. A generated module uses it |
| `datalayout` | The data layout of LLVM in `rt.bc`. A generated module uses it |
| `abi` | The number of the interface, from the function `rcl_abi_N` |
| `rust`, `llvm` | The versions of Rust and LLVM that built the pack |
| `spec.commit` | The commit of `spec.lock` |
| `spec.contracts` | The SHA-256 of every file under `rnclang/spec/contracts/`, by its path |
| `link.flavor` | The flavor of `rust-lld`: `gnu` or `darwin` |
| `link.merged` | The arguments of `rust-lld -flavor <flavor>` for the link mode `merged`, which names `rt.bc` and `rt-native.a` |
| `link.objects` | The arguments for the link mode `objects`, which names `rt.a` in the place of `rt.bc` |
| `link.library` | The arguments for a shared library of a scenario (docs/abi.md, section "Functions of the module"), with `rt.bc`. A pack for glibc has only this one |
| `files` | The SHA-256 of every other file of the pack, by its path |

In the arguments, `{pack}` stands for the directory of the pack, `{input}`
for the bitcode of the scenario, and `{output}` for the program. In
`link.library`, `{output}` is the library, `{name}` its file name, and
`{symbol}` the function that it exports, such as `site_library`; for Linux
`library.map` does that. The name of the library for the loader is `{name}`,
and on macOS `@rpath/{name}`. `runcil` replaces them and passes each argument
as it is, without a shell.

The two link modes (design/architecture.md, section 4.3) differ in the
runtime only. `merged`, the default of `runcil build`, takes the bitcode of
the scenario and `rt.bc` together, with link-time optimization at level 1
(`--lto-O1`): the bitcode is already optimized, and level 2 doubled the time
of a link for the same size. `objects`, the default of `runcil run`, takes
`rt.a`, which was compiled when the pack was built, so a link takes
hundredths of a second. In both modes the linker removes what the scenario
does not reach (`--gc-sections`, `-dead_strip`). The arguments keep
`rust_eh_personality` (`-u`): the runtime defines it, and objects of
`libcompiler_builtins.a` that the link pulls in after the optimization refer
to it.

For both macOS architectures the pack asks the linker to add an ad hoc
code signature in each link mode. On macOS, `cargo xtask abi-test` runs
`codesign --verify --strict` on each linked program, including Intel
programs built on Apple silicon.

## C and assembly

Some crates of the runtime compile C and assembly in their build scripts
with the crate `cc`: `ring`, which `russh` and `rustls` use for their
cryptography, is one. Such a script links a static library
(`cargo:rustc-link-lib=static=…`). `rt.bc` refers to its functions but does
not hold them, and `rt.a` holds a copy of its objects. The task reads the
libraries from the messages of cargo, puts their objects into `rt-native.a`
with `llvm-ar` and takes them out of `rt.a`, so the pack holds each object
once. A library of another kind, such as a shared one, fails the build, and
so does a library without objects. Without such crates `rt-native.a` holds
only the object with the symbol of the layout.

`cc` puts the objects into the library with `ar`. The task sets
`AR_<target>` to the `llvm-ar` of the Rust release, unless the variable is
set, because the `ar` of macOS leaves the objects of a Linux target out of
the archive without an error.

The task passes `-g0` and `-ffile-prefix-map` for each path of the table
in the next section to the C compiler, through `CFLAGS_<target>`. `cc`
puts these flags after those of the build script, so the objects carry no
debug information, like the Rust code of the profile `pack`, though `ring`
asks for it. `cc` splits the variable at white space, so a path with a
space fails the build. For macOS
it sets `MACOSX_DEPLOYMENT_TARGET`, when it is not set, to the default of
rustc for the target (11.0 for arm64, 10.12 for Intel): the C compiler
would otherwise take the version of the SDK and make objects that ask for a
newer system than the rest of the program.

Each target needs a C compiler for it:

| Target | C compiler |
|---|---|
| `aarch64-apple-darwin`, `x86_64-apple-darwin` | `cc` of Xcode or of its Command Line Tools, which builds for both processors |
| `x86_64-unknown-linux-musl` | `musl-gcc` (the package `musl-tools` of Debian and Ubuntu) or `x86_64-linux-musl-gcc`; `cc` finds either in `PATH` |
| `aarch64-unknown-linux-musl` | `musl-gcc` on an arm64 machine with `CC_aarch64_unknown_linux_musl=musl-gcc`, because `cc` looks for `aarch64-linux-musl-gcc` by default |
| `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` | `cc` of a machine with that target |

The workflow `Packs` installs `musl-tools` for the packs with musl and sets
that variable for arm64.

## Paths of the build machine

A pack holds no path of the machine that built it. A pack built from the
same commit in another directory has the same files, and its archive has
the same digest. The task builds the runtime with `--remap-path-prefix` for
every crate, through `CARGO_ENCODED_RUSTFLAGS`:

| Path | Becomes |
|---|---|
| The workspace | `.` |
| The cargo home, with the crates of the registry | `/cargo` |
| The Rust sysroot | `/rustc/sysroot` |
| The sources of the standard library in the sysroot, `lib/rustlib/src/rust` of the component `rust-src` | `/rustc/<commit of rustc>`, the paths that the standard library has without that component |

The paths of `--emit` are relative to the workspace, because cargo puts a
hash of the arguments of `cargo rustc` into the name of the object in
`rt.a`. After the build, the task searches every file of the pack and the
text of `rt.bc` for the paths of the table, and fails if it finds one. A
relative `CARGO_HOME` is taken from the directory in which the task runs.
The search skips a path that is the same as its replacement, such as
`CARGO_HOME=/cargo`: such a path cannot be told from its remapped form.

The task writes the archive itself, as a tar in the ustar format: the
entries are sorted by path, and every entry has the time 0, the owner and
the group 0, and the mode 0644, or 0755 for a directory and for a file that
may be executed. `zstd` then compresses it.

## Licenses

`licenses/` holds the license of this repository (`LICENSE`), the notices of
the Rust standard library with their license texts
(`rust/COPYRIGHT-library.html`, `rust/licenses/`, from `share/doc/rust` of
the Rust release), the notice of musl for Linux (`musl/COPYRIGHT`, kept in
`xtask/licenses/` because the Rust release does not carry it), and the
license files of every crate that the runtime links
(`crates/<name>-<version>/`). A crate without a license file fails the
build, unless `CRATE_LICENSES` of `xtask/src/pack.rs` names the license of
the repository that publishes it, kept in `xtask/licenses/`. `russh`,
`russh-cryptovec` and `russh-util` publish none; their repository has
`LICENSE.txt` (Apache-2.0), copied from the tag `v0.67.1` to
`xtask/licenses/russh/`.

## The variant `test`

```text
cargo xtask pack --target <triple> --variant test
```

builds the pack of the conformance harness, `target/packs/<os>-<arch>-test/`
and `target/packs/pack-<os>-<arch>-test.tar.zst`. Its runtime is built with
the cargo feature `world` of `rcl-rt-pack`, which turns on the feature of
the same name of `rcl-rt`: the scripted host of conformance/README.md,
section "Built programs".

A program of this pack that starts with the variable `RUNCIL_WORLD=fd:R,W`
works on no real machine. Both entries, `rcl_run` and `rcl_run_case`, read
the variable. Every call of a machine, every opening and closing of a
session other than `local`, every time that passes, every secret and every
line of a prompt is then a request to the harness. No signal cancels the
run, because the harness cancels it on the clock of the case. A value that
does not name two open file descriptors ends the program with the status 2.
Without the variable, the program runs as one of a normal pack.

The interface is the same: the variant exports no other function, and its
`abi.ll` and `abi.json` are those of the normal pack. `pack.json` has the key
`variant` with the value `test`; a normal pack has no such key. The build
of the variant has its own directory, `target/packs/build/<triple>-test/`.

The task checks that the runtime of a normal pack holds no code of the
module `world`: neither the text of `rt.bc` nor the symbols of `rt.a` name
`rcl_rt::world`. For a test pack it checks that they do, so that the check
can see such code.

## Tests and releases

`cargo xtask abi-test --target <triple>` builds the pack, links modules
written in IR against it in both link modes, checks that a program holds no
symbol of an operation that it does not use, and the ssh client only if it
opens an ssh session, checks
the sizes of the program with one `message` and of the program with `ssh`
and `sudo`, and runs the programs where the machine can (docs/abi.md,
section Tests). A change that makes a program larger than its limit in
`xtask/src/abi_test.rs` makes the runtime smaller, or raises the limit and
gives the reason in its pull request.

The task checks the linked programs for the code that runs over inventory
hosts and the code that selects steps by tag. The scenario in `inventory.ll`
and the mixed bundle in `inventory-cases.ll` need the inventory reader.
Only `abi.ll` needs tag selection. Every other executable example must
omit both paths, including the programs of cases without an inventory
parameter, the library example and the program with SSH.

For a new optional component, pick a symbol that survives both link modes
in a program that needs it. Check its absence in the other programs too.
Run the examples to check their behavior. A size limit cannot detect a
small unwanted dependency, and a missing symbol alone can mean that the
linker inlined the function.

`cargo xtask abi-test --target <triple> --variant test` does the same with
the test pack, except that it does not check the size of the program with
one `message`: a test pack also holds the scripted host. It runs every
program again, without `RUNCIL_WORLD`. It also links
`crates/rcl-rt-pack/tests/world.ll`, a program of two cases, the example of
conformance/README.md and a step on a `sudo` session, and runs it in seven
run cases: the task stands for the harness on two pipes, answers the
requests of the program, and compares the exit status, the standard output,
every request, and the event `end`. Then it starts that program and the
sample program with a value of `RUNCIL_WORLD` that names one descriptor, and
expects the status 2 from both entries.

The workflow `Packs` builds and tests the six packs on Linux runners for
Linux and on macOS runners for macOS, and writes the size of every file into
the summary of the run. It also runs the test of the variant `test` for each
target that has programs, without an archive. Then it writes `SHA256SUMS` of
the six archives of the normal packs.

A tag `v*` creates the release of the tag with these seven files. The tag is
`v` and the `version` in `Cargo.toml`, which every program prints with
`--version`, so a pull request sets the version before the tag. The workflow
refuses another tag before it builds anything.

Every other run, such as that of a pull request or a manual start, does the
same work and publishes nothing. `toolchain.lock` of rnclang/runcil names the
archives by their digests, so a published release is never changed: the
workflow fails if the tag has a release. If a run for a tag fails before that,
start its failed jobs again. A mistake in a published pack needs a new tag.

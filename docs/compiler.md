# How the compiler uses the runtime

[`runcil`](https://github.com/rnclang/runcil) checks a scenario, writes LLVM
IR for it and links that with the runtime. The generated module holds tables
that describe the steps and one function for each expression. The runtime
binds the arguments, runs the steps, reports the progress and writes the
output of the scenario.

## The parts

| Part | What it is |
|---|---|
| [`crates/rcl-rt`](../crates/rcl-rt) | The engine: sessions, operations, policies, dry runs, the command line, events and records |
| [`crates/rcl-value`](../crates/rcl-value) | Values, operators, conversions, standard functions and the text of templates |
| [`crates/rcl-rt-pack`](../crates/rcl-rt-pack) | The static library with the C interface |
| [`crates/rcl-spec`](../crates/rcl-spec) | The pinned files of the specification |

The compiler links no crate of the engine. It takes the runtime as a
[pack](pack.md), which holds LLVM bitcode and native objects for one target.
The [C interface](abi.md) has the rules for the calls, and the
[ABI reference](abi-reference.md) lists every symbol. A few
[standard functions](../crates/rcl-value/src/func) are internal to Rust until
they have an entry there.

## Shared values

The checker folds constants with the same `rcl-value` that a program uses, so
both compute the same results. The crate does not depend on the engine. Pin
it to the revision of the packs when you build a compiler.

## Templates

The [text module](../crates/rcl-value/src/text.rs) evaluates guarded sections
and inserts their fragments. The compiler removes the margin of a text, folds
it and passes the literal parts. A section evaluates its separator after its
texts, even when it is empty. The frame ABI calls the generated body.
Iteration and the insertion of fragments still use internal services in Rust.

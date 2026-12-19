# Runcil runtime

The runtime of [Runcil](https://github.com/rnclang/rnclang): processes, files, sessions over SSH
and sudo, network operations, progress output, and the other services that a
scenario calls. It is written in Rust and compiled to LLVM bitcode, which
[runcil](https://github.com/rnclang/runcil) links with the code of a scenario into one static
program.

**Status:** design. Nothing is stable yet.

Runcil has three repositories:

- [rnclang/rnclang](https://github.com/rnclang/rnclang): the specification of the language.
- [rnclang/runcil](https://github.com/rnclang/runcil): the `runcil` command, which checks, formats,
  lints, runs and builds scenarios.
- [rnclang/runtime](https://github.com/rnclang/runtime): the runtime that every built program
  contains.

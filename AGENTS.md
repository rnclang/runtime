# AGENTS.md

This repository is the Runcil runtime, written in Rust. The specification in
[rnclang/rnclang](https://github.com/rnclang/rnclang) decides what Runcil means. These are the rules
for every change, for people and for coding agents.

## Where work happens

Work on a branch that starts at `origin/master`, in a linked worktree when
several changes are in progress. Do not touch changes that are not yours.
`master` accepts only squash merges of pull requests.

## Before the change

Apply the [rule for compiled programs](https://github.com/rnclang/rnclang/blob/master/design/architecture.md#44-what-belongs-in-a-compiled-program)
to every runtime subsystem. Omit code and data a program cannot use under
any supported invocation. For each optional component, check a program
that needs it and one that cannot use it, in both link modes. Inspect the
linked artifacts and exercise the behavior (see [pack tests](docs/pack.md#tests-and-releases)).

1. Find the nearest implementation, its caller, and its tests.
2. Every pull request closes at least one existing issue. Open an issue before
   a change that alters behavior.
3. Make the smallest complete change. Fix the cause instead of weakening a
   check or an assertion.

## The language

- The specification decides. If the code has to differ, propose the change in
  rnclang/rnclang first and link it from the pull request.
- The files of the specification are in `rnclang/`, which is downloaded and
  is not in git. `spec.lock` pins a commit of rnclang/rnclang and the SHA-256
  of every file. `cargo build` fetches the files by itself, and
  `cargo xtask spec` does it alone. A file that an issue calls
  `spec/contracts/core.yaml` or `conformance/run/...` is
  `rnclang/spec/contracts/core.yaml` or `rnclang/conformance/run/...` here.
  Build scripts find the files with `rcl_spec::for_build()`, and tests with
  `rcl_spec::dir()`. Do not edit the files in `rnclang/`: the next build
  restores them.
- A change of the pin is a pull request that changes `spec.lock`, written by
  `cargo xtask spec update <tag, branch or commit>`, together with the code
  that the new files need. `spec update` downloads the archive again and
  does not trust the cache. `cargo xtask spec check` verifies the lock and
  removes the cached archive if it differs.
- `RUNCIL_SPEC_DIR` points the build at another directory, such as a checkout
  of the specification, without verification. `RUNCIL_OFFLINE=1` turns
  downloads off. The archives are cached in `~/.cache/rnclang/spec/`.

## Conformance cases

The conformance cases of the specification are the shared tests of every
implementation. A case starts from source text, and this repository has no
parser and no checker. So the runtime tests itself in two ways:

- unit tests of each module;
- step tables that a test builds by hand, run by the engine against a
  scripted machine.

Where an acceptance criterion of a runtime issue names conformance cases, run
the harness of [rnclang/runcil](https://github.com/rnclang/runcil) with
`rcl-rt` patched to the branch of the pull request. If that harness cannot run
the cases yet, say so in the pull request. The issue of rnclang/runcil that
depends on the runtime issue then closes the criterion.

## Rust code

- The toolchain is pinned once, in `rust-toolchain.toml`.
- The workspace has five crates. `crates/rcl-rt` is the runtime.
  `crates/rcl-value` holds pure values, operators, standard functions and
  template text. The checker uses it at the same revision as the packs.
  `crates/rcl-rt-pack` is the static library that exports the C interface.
  `crates/rcl-spec` fetches and verifies the files of the specification;
  rnclang/runcil uses it too. `xtask` holds the tasks that need more than
  `cargo`; run it with `cargo xtask`. `cargo xtask pack --target <triple>`
  builds a pack (docs/pack.md), and `cargo xtask abi-test` links a module
  written in IR against the pack of this machine and runs it.
- Every module has a module comment (`//!`) that says what the module is for.
- No global state: no `static mut`, no lazy or mutable global, no
  thread-local state. A module gets its clock, its sink of events and its
  machines as parameters, so that a test can replace them.
- `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` pass. An
  `#[allow(...)]` names the lint and says why in a comment.
- Every crate and every public item has a doc comment. `cargo doc --no-deps`
  passes with `RUSTDOCFLAGS="-D warnings"`.
- `unsafe` belongs in the module `abi`. Anywhere else it needs a comment that
  says why it is sound, and every `unsafe` block has a `// SAFETY:` comment.
- Every dependency has a license that `deny.toml` allows, because the runtime
  is linked into every program that runcil builds.
- Change dependencies with `cargo add` or `cargo update`, and commit
  `Cargo.lock`.

## Tests

- A bug fix has a regression test that fails without the fix.
- Tests are black-box by default and use table rows that hold data.
- Run the checks of CI before a pull request.

## Text

Use plain American English in code, comments, documentation, issues, and pull
requests: short sentences, concrete nouns, active voice. Update the
documentation in the same change when behavior changes.

## Pull request descriptions

Use [the template](.github/pull_request_template.md), keep its headings, and
start with `Summary`. Describe the complete difference to `master`. Say which
checks passed, failed, or did not run.

### Before and after diagram

Every pull request has a simple fenced Mermaid diagram in `Expected outcome`
with the parts `Before` and `After (with this PR)`, showing the same scenario.
For internal changes, show what changes for a contributor.

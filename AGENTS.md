# AGENTS.md

This repository is the Runcil runtime, written in Rust. The specification in
[rnclang/rnclang](https://github.com/rnclang/rnclang) decides what Runcil means. These are the rules
for every change, for people and for coding agents.

## Where work happens

Work on a branch that starts at `origin/master`, in a linked worktree when
several changes are in progress. Do not touch changes that are not yours.
`master` accepts only squash merges of pull requests.

## Before the change

1. Find the nearest implementation, its caller, and its tests.
2. Every pull request closes at least one existing issue. Open an issue before
   a change that alters behavior.
3. Make the smallest complete change. Fix the cause instead of weakening a
   check or an assertion.

## The language

- The specification decides. If the code has to differ, propose the change in
  rnclang/rnclang first and link it from the pull request.
- The conformance cases of the specification are the shared tests of every
  implementation.

## Rust code

- The toolchain is pinned once, in `rust-toolchain.toml`.
- `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` pass. An
  `#[allow(...)]` names the lint and says why in a comment.
- Every crate and every public item has a doc comment.
- `unsafe` stays in the modules that need it, and every `unsafe` block has a
  `// SAFETY:` comment.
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

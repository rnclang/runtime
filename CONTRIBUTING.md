# Contributing to the Runcil runtime

Thanks for your interest in Runcil. This page covers questions, issues, and
pull requests. [AGENTS.md](AGENTS.md) has the rules for every change.

## Code of Conduct

Participation is covered by the [Code of Conduct](CODE_OF_CONDUCT.md).

## Ways to contribute

- Ask questions and discuss ideas in [Discussions](https://github.com/rnclang/runtime/discussions).
- Report bugs and request features in [Issues](https://github.com/rnclang/runtime/issues). The issue
  forms ask for what is needed.
- Improve the documentation.
- Submit pull requests for fixes and features.

## Pull requests

- Create a branch from `master`.
- Every pull request closes at least one existing issue.
- Keep pull requests small and focused, with tests and documentation.
- Use the [pull request template](.github/pull_request_template.md).
- A pull request must pass all checks, and its review conversations must be
  resolved.

## Development

The Rust toolchain is pinned in `rust-toolchain.toml`; rustup installs it on
the first `cargo` command.

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
cargo xtask abi-test
cargo deny check
```

`cargo xtask abi-test` links a module written in LLVM IR with the bitcode of
the runtime and runs it ([docs/abi.md](docs/abi.md)). It needs the component
`llvm-tools` of the toolchain, which rustup installs, and a C compiler as
`cc` for the last link.

`cargo deny` is not part of the toolchain. Install it with
`cargo install cargo-deny --locked`.

## Commit messages

Use the form `type: summary` in the imperative, such as
`feat: build programs for linux/arm64` or `fix: keep the mode of a copied file`.

## Security

Report a vulnerability with a [private report](https://github.com/rnclang/runtime/security/advisories/new).
Do not open a public issue for it.

## License

By contributing, you agree that your contributions are licensed under the MIT
License of the project.

# Contributing to paddock

Thanks for your interest. `paddock` is a local PHP/Node dev environment: the
`paddock` CLI, the `paddockd` daemon, a privileged helper, and a desktop app in `app/`
(`gui/` holds the retired SwiftUI app).

## Getting started

```bash
cargo build                                # everything, including the dply.io client
cargo build -p paddock --no-default-features   # core only: no dply account needed
cargo test --workspace
cargo fmt --all
cargo clippy --workspace --all-targets
```

Requires Rust 1.82 or newer. The daemon and CLI target macOS and Linux; Windows
support is best-effort for now.

## The `dply` feature

The dply.io platform integration (`paddock login`, `paddock logout`, `paddock whoami`,
`paddock dply ...`, `paddock parity`) lives behind the `dply` cargo feature on the `paddock`
crate. It is on by default. Everything else must keep working without it, so
check `cargo build -p paddock --no-default-features` before sending a change that
touches the CLI.

## Pull requests

- Keep changes focused; one concern per PR.
- Add or update tests where behaviour changes.
- Make sure `cargo fmt`, `cargo clippy` and `cargo test` pass for what you touched.
- Describe the why in the PR, not just the what.

## Licensing of contributions

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this project, as defined in the Apache-2.0 license, is dual
licensed under MIT OR Apache-2.0, without any additional terms or conditions.

## Conduct and security

Participation is governed by the [Code of Conduct](CODE_OF_CONDUCT.md).
Report vulnerabilities privately as described in [SECURITY.md](SECURITY.md),
not in public issues.

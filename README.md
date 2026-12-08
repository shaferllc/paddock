<div align="center">

<img src="docs/images/icon.png" width="128" alt="Paddock icon">

# Paddock

**Your whole local development environment, in one app.**

`.test` sites with HTTPS, databases and services, debugging tools, and sandboxes for AI coding agents.

[Features](#features) · [Get started](#get-started) · [Documentation](#documentation)

<img src="docs/images/sites.png" width="900" alt="The Sites screen: projects with their .test address, PHP version, HTTPS switch and staging and production links">

</div>

## Features

**Sites and languages**
- Every project gets a `.test` address with trusted HTTPS.
- PHP with a version, extensions and Xdebug per site; Node, Python, Ruby, Go and Rust apps run next to it and start on the first visit.
- New projects from templates, one-click repo setup, and WordPress management.
- Projects and groups, with staging and production links for each site.

**Databases and services**
- Postgres, MySQL, MariaDB, Redis, MongoDB, ClickHouse, search, queues, object storage and more.
- Snapshots, a built-in browser, backups before destructive actions, and version upgrades with rollback.
- Open any site or database in your editor, terminal or database app.

**Debugging**
- Tinker (a live code console) for many languages, locally or over SSH, Docker, Podman and Kubernetes.
- Dumps, queries, mail, exceptions, logs, webhooks, outgoing requests, performance and profiling.

**AI agents and automation**
- Boxes: isolated, throwaway copies of a site, or empty workspaces, for coding agents. See the [limits of that isolation](docs/boxes.md).
- An MCP server (read-only unless you allow more), a REST API and a web dashboard.
- [Plugins](docs/plugins.md) add commands, scheduled jobs, AI tools, pages and templates.

It is a local tool, not a hosting service. It can optionally deploy to and manage the [dply](https://dply.app) platform.

| Services | Boxes |
|---|---|
| ![Services screen](docs/images/services.png) | ![Boxes screen](docs/images/boxes.png) |

<sub>Screenshots use sample data.</sub>

## Get started

macOS on Apple Silicon is the main target. Linux support is partial and Windows is experimental.

Build the app from source (needs Rust and Node):

```bash
git clone https://github.com/shaferllc/paddock.git
cd paddock/app
npm install
npm run tauri build -- --bundles app
```

Move the built `Paddock.app` to `/Applications` and open it. The app walks you through the one-time setup, which asks for your password to trust the local certificate and bind ports 80 and 443. Then:

```bash
paddock park ~/Code        # every folder in it becomes name.test
paddock secure my-app      # HTTPS
paddock doctor             # check that everything is healthy
```

## Documentation

| Topic | Guide |
|---|---|
| Every command | [docs/cli.md](docs/cli.md) |
| Languages, frameworks and site types | [docs/site-types.md](docs/site-types.md), [docs/runtimes.md](docs/runtimes.md) |
| Starting and setting up projects | [docs/new-project.md](docs/new-project.md), [docs/repo-commands.md](docs/repo-commands.md) |
| Databases and backups | [docs/engines.md](docs/engines.md), [docs/backups.md](docs/backups.md) |
| Boxes for AI agents | [docs/boxes.md](docs/boxes.md) |
| MCP and API | [docs/mcp.md](docs/mcp.md), [docs/api.md](docs/api.md) |
| Plugins | [docs/plugins.md](docs/plugins.md) |
| WordPress | [docs/wordpress.md](docs/wordpress.md) |
| Sharing a local site | [docs/sharing.md](docs/sharing.md) |

## Upgrading from `dpl` / dply local

Paddock is the new name of the project formerly called `dpl` / "dply local".

| Before | Now |
|---|---|
| `dpl`, `dpld`, `dpl-helper` | `paddock` (alias `pdk`), `paddockd`, `paddock-helper` |
| `~/.dpl` | `~/.paddock` |
| `DPL_*`, `DPLD_*` env vars | `PADDOCK_*`, `PADDOCKD_*` (the old names still work, with a note) |
| `dpl.toml` | `paddock.toml` (`dpl.toml` is still read, with a note) |
| LaunchDaemon `com.dply.dpld`, LaunchAgent `com.tomshafer.dpld` | `dev.paddock.paddockd`, `dev.paddock.paddockd.agent` |

The first `paddock` / `paddockd` run moves `~/.dpl` to `~/.paddock` (one atomic
rename, nothing is copied or deleted) and leaves a `~/.dpl` symlink so old
absolute paths keep working. If both directories exist and hold data, nothing is
touched and `paddock doctor` / `paddock migrate` report it. `paddock migrate` runs
the move on demand and lists old services still installed; `sudo paddock setup`
(or `paddock daemon install`) replaces the old LaunchDaemon / LaunchAgent, and
`sudo paddock unsetup` removes both generations. A deprecated `dpl` shim execs
`paddock`; `dpld` is not shimmed because its launchd label changed.

## Workspace layout

| Crate        | Binary       | Role |
|--------------|--------------|------|
| `paddock-core`   | —            | Shared vocabulary: paths, IPC protocol, local config, cross-platform seams. |
| `paddock-dply`   | —            | Full Rust client for the dply v1 API (parity with the PHP `dply` CLI). |
| `paddock`        | `paddock`        | The CLI. Local commands talk to `paddockd`; `paddock dply …` talks to dply directly. |
| `paddockd`       | `paddockd`       | Per-user daemon: proxy + DNS + PHP-FPM + services (built out over phases). |
| `paddock-helper` | `paddock-helper` | One-shot privileged helper: CA trust, resolver config, low-port binding. |

## Development

```bash
cargo build
cargo test --workspace
cd app && npx tsc --noEmit && npx playwright test

# without the dply integration
cargo build -p paddock --no-default-features
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [SECURITY.md](SECURITY.md).

All worktrees share one cargo build cache, `~/.cargo/build/paddock`
(see `.cargo/config.toml`). Binaries still land in each worktree's `./target`.
Builds from different worktrees wait for each other, and `cargo clean` in any
one of them empties the cache for all.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution
intentionally submitted for inclusion in this project, as defined in the
Apache-2.0 license, is dual licensed as above, without any additional terms or
conditions.

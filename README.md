# Paddock (`paddock`, alias `pdk`)

A **local development platform**: serve `.test` sites over HTTP/HTTPS, run
multiple PHP versions, run Go/Rust/Node/Python/Ruby apps next to them, and manage
local databases and services. It is not a hosting service. It is written in Rust
in the mold of [yerd](https://github.com/forjedio/yerd), and it **can also talk
to the [dply](https://dply.app) deployment platform** so you can push and manage
a local project from the same cockpit.

Rootless for daily use; elevates once at setup. macOS + Linux.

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

## Status

**Phases 0–6 are in.** paddock is a working local dev environment.

- **dply integration** — `paddock dply …` mirrors the whole dply CLI surface
  (`edge:*`, `sites:*`, `site:env`, `servers:*`, `insights:*`, `imports:*`,
  `operator:*`) with `--host`/`--json`; `paddock login` uses the device-auth flow and
  shares `~/.dply/config.json` with the PHP `dply` CLI both ways.
- **Local serving** — `.test` sites over an HTTP/HTTPS proxy to per-site php-fpm
  pools, wildcard DNS responder, and a local CA for trusted HTTPS. `:80`/`:443`
  are handed to `paddockd` by a launchd-activated socket (installed via
  `paddock setup`); the daemon runs as the login user, never root.
- **PHP** — multi-version management and per-site pinning, an extension manager,
  and per-site Xdebug modes (one php-fpm pool per mode).
- **Services** — database engines, mail capture (SMTP sink with per-site
  mailboxes + a MIME/HTML viewer), a debug-dump receiver, and Cloudflare tunnels.
- **Node** — per-site version pins (`.nvmrc`, driven by fnm/nvm) plus a
  package-manager fan-out: `paddock node deps` / `paddock node run <script>` across every
  site with a `package.json`, each through its own agent (npm/pnpm/yarn/bun) and
  its own Node pin.
- **Tooling** — `paddock doctor` health checks with one-click fixes, `paddock parity`,
  and Valet import.
- **GUI** — `Paddock.app` (Tauri, in [`app/`](app/)), a front-end that drives the
  same `paddock` binary the terminal uses and bundles it with `paddockd`.
  Download `Paddock.dmg` from the
  [releases page](https://github.com/shaferllc/paddock/releases).

Not yet: using `SMAppService` for a resident helper (setup is a `sudo` command).

## Go and Rust frameworks

Besides PHP, paddock runs any project that has a *site type* (`paddock adapters`): it
starts the project's own command on the first visit, waits for the port, proxies
`name.test` to it, and stops it when idle. Linking a project that looks like one
**suggests** a type (`paddock link` prints the `paddock adapter set <site> <type>` line,
and `paddock sites --json` has `suggested_type`); it is never enabled for you,
because a site type runs the repository's own commands.

| Type | Framework | Status | Runs |
|---|---|---|---|
| `laravel-go` | [Laravel for Go](https://laravel.com/go/docs) (official, beta) | docs-verified | `~/.laravel/bin/laravel dev` (else `go run .`) |
| `laravel-rust` | [Laravel for Rust](https://laravel.com/rust/docs) (official, beta) | docs-verified | `~/.laravel/bin/laravel dev` (else `cargo run`) |
| `goravel` | [Goravel](https://www.goravel.dev) (community) | docs-verified | `air` when installed and `.air.toml` exists, else `go run .` |
| `ruskit` | [Ruskit](https://ruskit.rs) (community) | `cargo kit dev` verified; port handling not | `cargo kit dev` |
| `renox` | [Renox](https://docs.rs/renox) (community, Axum) | `rnx serve` verified; port pinned to its default 3000 | `rnx serve` |
| `go`, `rust` | any Go module / Cargo package | generic | `go run .` / `cargo run` |

Both official frameworks are pre-1.0 and may change. paddock gives them
`SERVER_HOST`/`SERVER_PORT` per site, probes `/up` for readiness, shows Go and
cargo build progress and compiler errors on the interim page, and, unless the
project's `.env` already chose a database, points `DATABASE_URL` at a running
local Postgres or MySQL service. Laravel Rust's dev server honouring
`SERVER_PORT` is taken from its deployment docs and is untested.

```bash
paddock laravel install              # shows the official installer command, asks first
paddock laravel new blog --go        # or --rust; shells out to the real `laravel new`
paddock laravel console route:list   # --site <name> from anywhere
paddock laravel status               # which `laravel` wins on PATH (Herd/Composer can shadow it)
paddock go install                   # checks Go, installs air with `go install`
paddock goravel artisan list         # go run . artisan list
paddock rust install [--with ruskit|renox]
paddock rust kit migrate             # cargo kit ...   (Ruskit)
paddock rust rnx route:list          # rnx ...         (Renox)
```

The desktop app shows each site's type, offers the detected type with a
confirmation, and has a console runner, database creation and install helpers
for these frameworks in the site drawer. Note: Laravel Rust apps share a build
directory across projects, so use `cargo clean --workspace`, not `cargo clean`.

## Build & run

```bash
cargo build
cargo test -p paddock-dply          # client + config-store tests

# no dply account needed: build the CLI without the platform integration
# (drops `paddock login/logout/whoami`, `paddock dply ...` and `paddock parity`)
cargo build -p paddock --no-default-features

# start the daemon (foreground for now)
./target/debug/paddockd &

./target/debug/paddock ping                 # -> pong
./target/debug/paddock login                # device-flow login to dply
./target/debug/paddock dply edge:sites      # list your edge sites
./target/debug/paddock dply sites:show my-site
./target/debug/paddock dply edge:logs my-site --tail
```

Target a non-default dply host per invocation with `--host`, e.g.
`--host=https://dplyi.test` for a local instance.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution
intentionally submitted for inclusion in this project, as defined in the
Apache-2.0 license, is dual licensed as above, without any additional terms or
conditions.

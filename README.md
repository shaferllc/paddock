# dply-local (`dpl`)

A **local development platform**: serve `.test` sites over HTTP/HTTPS, run
multiple PHP versions, run Go/Rust/Node/Python/Ruby apps next to them, and manage
local databases and services. It is not a hosting service. It is written in Rust
in the mold of [yerd](https://github.com/forjedio/yerd), and it **can also talk
to the [dply](https://dply.app) deployment platform** so you can push and manage
a local project from the same cockpit.

Rootless for daily use; elevates once at setup. macOS + Linux.

## Workspace layout

| Crate        | Binary       | Role |
|--------------|--------------|------|
| `dpl-core`   | —            | Shared vocabulary: paths, IPC protocol, local config, cross-platform seams. |
| `dpl-dply`   | —            | Full Rust client for the dply v1 API (parity with the PHP `dply` CLI). |
| `dpl`        | `dpl`        | The CLI. Local commands talk to `dpld`; `dpl dply …` talks to dply directly. |
| `dpld`       | `dpld`       | Per-user daemon: proxy + DNS + PHP-FPM + services (built out over phases). |
| `dpl-helper` | `dpl-helper` | One-shot privileged helper: CA trust, resolver config, low-port binding. |

## Status

**Phases 0–6 are in.** dply-local is a working local dev environment.

- **dply integration** — `dpl dply …` mirrors the whole dply CLI surface
  (`edge:*`, `sites:*`, `site:env`, `servers:*`, `insights:*`, `imports:*`,
  `operator:*`) with `--host`/`--json`; `dpl login` uses the device-auth flow and
  shares `~/.dply/config.json` with the PHP `dply` CLI both ways.
- **Local serving** — `.test` sites over an HTTP/HTTPS proxy to per-site php-fpm
  pools, wildcard DNS responder, and a local CA for trusted HTTPS. `:80`/`:443`
  are handed to `dpld` by a launchd-activated socket (installed via
  `dpl setup`); the daemon runs as the login user, never root.
- **PHP** — multi-version management and per-site pinning, an extension manager,
  and per-site Xdebug modes (one php-fpm pool per mode).
- **Services** — database engines, mail capture (SMTP sink with per-site
  mailboxes + a MIME/HTML viewer), a debug-dump receiver, and Cloudflare tunnels.
- **Node** — per-site version pins (`.nvmrc`, driven by fnm/nvm) plus a
  package-manager fan-out: `dpl node deps` / `dpl node run <script>` across every
  site with a `package.json`, each through its own agent (npm/pnpm/yarn/bun) and
  its own Node pin.
- **Tooling** — `dpl doctor` health checks with one-click fixes, `dpl parity`,
  and Valet import.
- **GUI** — `DplyLocal.app` (SwiftUI), a native front-end that drives the same
  `dpl` binary the terminal uses; privileged setup runs in-app behind the macOS
  authorization sheet.

Not yet: a Developer ID-signed bundle (so setup could use `SMAppService` for a
resident helper instead of a per-invocation authorization prompt).

## Go and Rust frameworks

Besides PHP, dpl runs any project that has a *site type* (`dpl adapters`): it
starts the project's own command on the first visit, waits for the port, proxies
`name.test` to it, and stops it when idle. Linking a project that looks like one
**suggests** a type (`dpl link` prints the `dpl adapter set <site> <type>` line,
and `dpl sites --json` has `suggested_type`); it is never enabled for you,
because a site type runs the repository's own commands.

| Type | Framework | Status | Runs |
|---|---|---|---|
| `laravel-go` | [Laravel for Go](https://laravel.com/go/docs) (official, beta) | docs-verified | `~/.laravel/bin/laravel dev` (else `go run .`) |
| `laravel-rust` | [Laravel for Rust](https://laravel.com/rust/docs) (official, beta) | docs-verified | `~/.laravel/bin/laravel dev` (else `cargo run`) |
| `goravel` | [Goravel](https://www.goravel.dev) (community) | docs-verified | `air` when installed and `.air.toml` exists, else `go run .` |
| `ruskit` | [Ruskit](https://ruskit.rs) (community) | `cargo kit dev` verified; port handling not | `cargo kit dev` |
| `renox` | [Renox](https://docs.rs/renox) (community, Axum) | `rnx serve` verified; port pinned to its default 3000 | `rnx serve` |
| `go`, `rust` | any Go module / Cargo package | generic | `go run .` / `cargo run` |

Both official frameworks are pre-1.0 and may change. dpl gives them
`SERVER_HOST`/`SERVER_PORT` per site, probes `/up` for readiness, shows Go and
cargo build progress and compiler errors on the interim page, and, unless the
project's `.env` already chose a database, points `DATABASE_URL` at a running
local Postgres or MySQL service. Laravel Rust's dev server honouring
`SERVER_PORT` is taken from its deployment docs and is untested.

```bash
dpl laravel install              # shows the official installer command, asks first
dpl laravel new blog --go        # or --rust; shells out to the real `laravel new`
dpl laravel console route:list   # --site <name> from anywhere
dpl laravel status               # which `laravel` wins on PATH (Herd/Composer can shadow it)
dpl go install                   # checks Go, installs air with `go install`
dpl goravel artisan list         # go run . artisan list
dpl rust install [--with ruskit|renox]
dpl rust kit migrate             # cargo kit ...   (Ruskit)
dpl rust rnx route:list          # rnx ...         (Renox)
```

The desktop app shows each site's type, offers the detected type with a
confirmation, and has a console runner, database creation and install helpers
for these frameworks in the site drawer. Note: Laravel Rust apps share a build
directory across projects, so use `cargo clean --workspace`, not `cargo clean`.

## Build & run

```bash
cargo build
cargo test -p dpl-dply          # client + config-store tests

# no dply account needed: build the CLI without the platform integration
# (drops `dpl login/logout/whoami`, `dpl dply ...` and `dpl parity`)
cargo build -p dpl --no-default-features

# start the daemon (foreground for now)
./target/debug/dpld &

./target/debug/dpl ping                 # -> pong
./target/debug/dpl login                # device-flow login to dply
./target/debug/dpl dply edge:sites      # list your edge sites
./target/debug/dpl dply sites:show my-site
./target/debug/dpl dply edge:logs my-site --tail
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
